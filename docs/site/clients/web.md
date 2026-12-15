# Web

`cookie daemon` serves a web client on the same port as its client endpoint.
Open it in a browser on the daemon's machine, or on a laptop or phone that
reaches that port (see [Remote access](../daemon/remote-access.md)). It does what the TUI does with the daemon's sessions and
the daemon itself: chat, approvals, subagents, history edits, goals,
attachments, skills, permissions, runtimes and machines, MCP servers,
providers, the configuration, memory, scheduled prompts, and plugins. Two things stay in the
TUI and the CLI; see [What the page does not do](#what-the-page-does-not-do).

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

- **Daemon URL.** The page fills it in from its own address:
  - `http` becomes `ws`, and `https` becomes `wss`;
  - the host and port stay the same;
  - `ws` is added to the page's directory.

  You can edit it; the page remembers the last URL it connected to.
- **Token.** It comes from a `cookie web` link, or you paste `[server] token`
  from the daemon's `config.toml`.
- **Connecting.** With both a URL and a token, the page connects without a
  click.
- **Forget this daemon** deletes the stored token and stops the daemon's
  [notifications](#notifications) in this browser. Once connected, the
  same button is in the connection panel (below), behind a confirmation.
- **A refused connection.** A browser shows a page no reason when the daemon
  refuses or closes its connection before the handshake, or nothing answers.
  The page says so and asks you to check the daemon URL and that the daemon
  is running.
- **Once connected**, the foot of the sidebar (see [Layout](#layout)) shows
  the connection's state: connected, connecting, reconnecting, or offline.
  Hover over it for the daemon's address and version, or click it for a
  panel with them, **Restart daemon** (see
  [Restarting the daemon](#restarting-the-daemon)), and **Forget this
  daemon**. Settings › This browser has
  **Forget this daemon** too.
  - **Dropped connection.** The page redials with the TUI's backoff,
    500 ms rising to 10 s, under the same client identity. A notice over
    the top of the page, which moves nothing under it, counts down to the
    next try (*Lost connection to the daemon. Reconnecting in 4 s…*) and
    says which attempt it is; the reason the connection closed is in its
    tooltip. Its **Retry now** redials at once, and so does the page when
    the network comes back or the tab shows again. Once reconnected, the
    open session is read first, and its title bar says **Syncing…** until
    it has caught up.
  - **Times.** The handshake carries the daemon's clock (client protocol
    4.3), and the page shows every time by it, so a browser whose clock is
    off does not write "in 3 minutes" or "-2m".
  - **Background tab.** When it becomes visible again, the page checks the
    connection.
  - **Separate clients.** Each browser tab is its own client.
- **Theme.** The theme button at the foot of the sidebar (in the header of
  the connect screen) cycles through system (a half circle), light (a sun),
  and dark (a moon). The choice stays in the browser.

## Setting up a daemon

A daemon that is not set up yet, with neither a provider connected and a
`default_model` its providers offer nor an [ACP agent](../extend/acp-agents.md)
that can run, or without its default agent (see
[onboarding](../quickstart.md)), offers a first-run sheet when the page
connects. Its steps start from what is already configured, with **Back** and
**Next**, a check on each step done, and a dashed number on each step passed
without being done (skipped); a new step opens at its top:

1. **How agents run**: **Model providers**, **An ACP agent**, or both. The
   steps below follow the choice.
2. **Provider**: the common providers first, each with what it needs:
   Anthropic, **ChatGPT** (sign in with a ChatGPT plan, no API key) and
   **OpenAI** (an API key) as two separate choices, Google, OpenRouter, and
   LM Studio for local models; a press opens its connect form, the same as
   Settings › Providers, where errors show and the form can be sent again.
   **All providers…** lists and searches every provider of the catalog.
   Several may be connected.
3. **Models**: the default model and its fallbacks. The models chosen sit on
   top in fallback order, by display name, each with its effort (the
   model's recommended level, else medium) and a × to take it out; below,
   the connected providers' models, a line each with their context size,
   searchable, a few per provider until **N more**. **Next** waits for a
   default model. **Customize helper models** (folded) picks the **small
   model**, for the subagents that carry out work, and the **utility
   model**, for approvals and session titles; each keeps what is
   configured, or the default model, unless one is picked.
4. **ACP agent** (the ACP path): the daemon's presets (Claude Code, Codex, Antigravity CLI)
   with what each machine needs, or **Another ACP agent**; where it runs,
   **on every machine** or **on this daemon's machine only**; and its ID,
   command, environment, and description, filled in from the preset, and
   whether it [searches its own tools](../extend/acp-agents.md#tools-on-demand).
   **Add ACP agent** declares it at once, and each runtime that offers it
   has a **Check**, which starts the agent there and says whether it works
   (`acp.check`). With an ACP agent, the model steps are optional.
5. **Tools** (optional): MCP servers that need no login, such as web
   search, documentation, and a browser, from the daemon's presets; one
   that runs a program runs on the runtime chosen there. **New sessions
   start with** sets `[agents] default`.

**Finish** (`onboarding.run`) is disabled, with what is still needed beside
it, until the daemon would be set up; it fetches the
[official agents](../extend/agents.md#official-agents) first when the
daemon has none. It ends on a summary of the settings written and **Start
your first session**, a new session drafted on the daemon's default agent. **Not now** closes the sheet; the browser
remembers it for this daemon, and Settings › **Set up Cookie** opens the
sheet again at any time, also on a daemon that is set up. Every page
connected to the daemon follows `onboarding.changed`: finishing in one tab
closes the sheet in the others. On a phone the sheet fills the screen.

The agent sheet lists the agents that cannot run now below a **Cannot
run now** divider, dimmed and with why (no model, with the model field or
provider that is missing; no connected machine offering an ACP agent; a
document whose inherited one is not there yet); they cannot be picked. An
agent you turned off is not listed.

The Agents view lists, above your agent documents, **Your agents** (the
official agents you run), the **ACP agents**, the **templates**, and,
folded under **Built-in helpers**, the internal agents cookie runs for
itself, each with where its
document comes from (`customized`, `replaced`, `follows _acp`; an official
document as shipped shows its version in its name's tooltip), why it
cannot run when the daemon says so, and its actions:
**Customize** (a document of yours that inherits the official one, or the
`_acp` template, with the inherited keys as comments, opened in the
editor), **Open** (yours), **Turn off** and **Turn on**, **Reset** (deletes
your document), and **Replace** (copies the official document whole, which
refreshes no longer change). Reset and Replace ask once more.

Click an agent's name, there or among your documents, to see what it
runs: it opens on **Resolved**, its document after every `inherit:` and
`{{default_prompt}}`, read-only ([agent shortcuts](../specs/agent-shortcuts.md)).
Above it, the documents it inherits are pills you can open, from yours to
the official one. In the text, a bar beside each key takes the colour of
the document it came from, and a tag names that document and what the key
replaced (`was ${default_model}`, `replaces 23 inherited rules`); **Mark
where each key comes from** turns them off. Model variables are followed
by what they resolve to, and the inherited prompt is folded to its first
lines. The documents' comments are kept; when the daemon cannot place
them, it says **Shown without comments**. A document of yours keeps
**Form** and **File** beside **Resolved**, and **Apply** saves the file.
An agent with no document of yours shows **Customize** and **Turn off** as
buttons.

## Layout

- **The sidebar.** One column on the left holds the whole page's
  navigation: **New session**, then the views in two columns (on a phone,
  a grid of tiles), then the sessions by project (see [Sessions and chat](#sessions-and-chat)), and
  at its foot **Settings**, the connection, and the theme button. The view
  shown is tinted and marked. On a desktop, drag its right edge to resize
  it (or focus the edge and use the arrow keys, Home and End); double-click
  it, or press Enter on it, to go back to the default width. The browser
  remembers the width. The views:
  - **Agents**: the agent documents and their presets, listed beside the
    one open;
  - **Skills**: the skills sessions can use;
  - **Memory**;
  - **Assets**: a project's assets (see [Assets](#assets));
  - **Machines**: the daemon's machines and its runtime registry;
  - **MCP servers**: every runtime's MCP servers;
  - **Schedules**: the daemon's cron jobs, shown only by a daemon of
    client protocol 1.15 or later (see
    [Schedules](#schedules));
  - **Settings**: **Set up Cookie** (see
    [Setting up a daemon](#setting-up-a-daemon)), `config.toml`,
    providers, plugins, and this browser's preferences.

  Choosing a session (or New session) returns to the conversation, and so
  does browser Back from another view.
- **Chat.** The title bar has the sidebar button, the session's title,
  the session's ID, the session's live badges, and the ⋮ menu of the
  session's commands.
  The **ID** is the one other sessions and the CLI reach a session by
  (`cookie cron create --session <id>`), small and muted after the title;
  a click copies it, and it shows a check for a moment. A subagent's has
  its handle before it, the name agents in its tree message it by, which a
  click copies too. When the bar is narrow the ID gives way in its middle
  (`01a1e57f…dfaf8acc`) before the title is cut, and still copies whole;
  on a phone it is beside the session panel's heading instead, where it
  also is on a desktop. ⋮ › **Copy session ID** copies it too, and a
  session row's ⋮ and right-click menus have **Copy session ID** as well,
  to copy a session's ID without opening it.
  The badges show what is live in the session, each only while it is: the
  calls running in the background, the approvals waiting, the prompt cache,
  the next fire of a [scheduled prompt](#schedules) into the session (an
  alarm clock with the
  time to go, such as `12m`, with `· 2` when two jobs fire into it, and
  `queued` while a fire waits for the running turn; its tooltip lists the
  jobs), and, once a request has measured it, the context's use as a ring,
  with the session's cost to the cent beside it (`42% · $0.31`; its tooltip
  has the cost to a hundredth of a cent, and a click opens **Usage**). The prompt cache shows as a
  flame with the minutes the cache stays warm (`41m`; `~` when the TTL is
  assumed, a dot when a compaction
  [before it expires](../sessions/compaction.md#before-the-cache-expires)
  is planned), its colour fading as the time runs out, then a snowflake and
  "cache expired"; its tooltip says when the last request went out, the
  TTL, and the plan. Click one for its tab in the session panel (below);
  the cache badge opens Usage, whose *Prompt cache* card shows the same. Click the title to rename the
  session (see [Renaming](#sessions-and-chat)). Below the transcript are
  the composer and the bottom bar. While a subagent's session is open, the
  title is a path from its root, such as
  `Fix the greeting › reviewer: check tests`: click a parent to go up to
  it. The ⋮ menu acts on the session shown.
- **Widths.**
  - **1024 px and wider:** the sidebar is pinned beside every view. The
    sidebar button hides and shows it, and the browser remembers the
    choice.
  - **640 to 1023 px** (a tablet, an unfolded foldable): the sidebar
    button shows the sidebar as the page, over the view, and hides it
    again. Choosing a session or a view, or browser Back, hides it too. As
    on a phone, the page opens on the sidebar: only a desktop's width has
    room for the sidebar and a new session side by side.
  - **Narrower, a phone:** see [Phones](#phones).
- **Sheets.** The session's panels open as a sheet on the right (from the
  bottom on a phone): approvals, the agent, model, permission mode, and
  preset pickers, compacting, skills, a message's actions, and the ⋮ menu.
  Usage, permission rules, the session's runtimes, the goal, background
  calls, the session's schedules and webhooks, and the diagnostics filter
  are the tabs of one sheet, the **session panel**, whose tabs carry the
  same counts as the badges. **Usage**, **Runtimes**, **Files**, and
  **Goal** are tabs with their names; the rest are under **More**, which
  takes the name of the one open and marks a hidden tab with something
  live. On a phone its tabs scroll sideways, the open
  one in view, and fade at the edge there is more to scroll to.
  On a phone a sheet rises from the bottom with a grip at its top: drag the
  grip (or the sheet's heading) down past about a third of the sheet, or
  flick it down, to close it; let go sooner and it springs back. Drag it up,
  or tap it, for the full height, and tap or drag down again to go back.
  With the keyboard, Enter on the grip does the same and Escape closes the
  sheet. A row's ⋮ menu and the project's emoji picker drag the same way.
  - **Schedules** lists the cron jobs that fire into the session, those an
    agent made in it that start sessions of their own, and the job that
    started it, each with when it fires, its next fire, who made it, its
    switch, and a ⋯ with **Run now**, **Edit** (in Schedules), and
    **Delete…**, which asks first; then **Schedule a prompt** for this
    session and **Open Schedules**.
  - **Webhooks** lists the same three groups of webhooks, each as a row of
    the [Webhooks](#webhooks) view (a click opens its page there); then
    **Add a webhook** for this session and **Open Webhooks**.
  - **Forwards** lists the forwards the session's agents made, each as a
    row of the [Forwards](#forwards) view with **Open** for a web app; then
    **Open Forwards**. The title bar counts the active ones, and a click on
    the count opens this tab.
  Browser Back (a phone's Back gesture too) closes the sheet first.
  A sheet or dialog takes the keyboard's focus when it opens (its first
  field, or its heading on a phone or a touch screen, so the on-screen
  keyboard stays down), keeps **Tab** inside
  itself, and gives the focus back to the button that opened it when it
  closes.
- **Right-click.** With a mouse, right-clicking a session's row opens its
  actions at the pointer (rename, pin, move, mark read or unread, delete),
  and right-clicking a project's header shows its buttons. Shift+right-click,
  and right-clicking selected text, a link, a field, or code, keep the
  browser's own menu.
- **Long lines** in code, diffs, and terminal output scroll inside their
  block, and a table wider than the reply scrolls sideways rather than
  breaking its words.

## Sessions and chat

- **Machines.** Once a session has two or more machines, attached or in its past
  calls, each call that ran on one names it on its row, as does its approval card,
  and a folded row lists the machines its work touched. A subagent's row names where
  it works, unless that is the only machine its parent is on.
- **Paths** show under the home directory of the runtime they belong to,
  as `~/web`, and absolute when that runtime reported no home (a daemon
  older than client protocol 1.7 reports none).
- **Sessions.** The page has no directory of its own, so the list shows
  every session, grouped by [project](../concepts/projects.md) (below). A
  daemon older than client protocol 1.8 keeps no projects: its list has a
  filter by the session's directory (its first workspace) instead, named
  by its runtime, such as `labpc · ~/api`.
  - **Rows.** Each session shows its title, then on the line below where
    it runs as badges and the relative time used for ordering. Opening a
    session, or making one, scrolls its row into view.
    A mark before each title says its state, each a shape of its own: an
    amber raised hand while an approval or a question waits for you in it
    or one of its subagents (`waiting for your approval`), even while its
    run goes on; a turning accent circle while it runs (still when the
    system asks for less motion); while it waits for something that will start its next
    run, what that is: a clock for a scheduled job, an hourglass for a
    background call, a robot for a subagent, a target for its goal, a plug
    for a plugin's or runtime's producer (its tooltip lists them all, such
    as `waiting on: goal, background call`); an amber pause while it is
    held (`held: stopped by you`), red when its runs kept failing; an
    amber power switch when a daemon restart interrupted it (*Interrupted
    by a daemon restart · Resume to continue*), also for a session the
    restarted daemon lists as interrupted before it has loaded it; a red
    cross when its last run failed, a paused circle when it was
    interrupted; and with none of these, an accent dot when it is unread.
    The others have none. Unread titles are bold, read
    ones quieter. The time's tooltip shows when the session was created
    and when its last event happened. On hover the time
    gives way to the row's ⋮, whose menu has every action of the row
    (Rename first, then pin, move, mark read or unread, share, and
    Delete… last), and the title ends before it. A daemon
    older than client protocol 1.9 does not say what a session waits on.
    A session a scheduled prompt started has a filled clock before its
    title, which names the job; click it to open the job in
    [Schedules](#schedules).
    A session with subagents has a chevron before its badges, which turns
    with its subagent tree; its chips (see Subagents) take the badges'
    place while its subagents wait for you or run. Hover over a row for its status and every
    workspace with its machine, runtime, and path, and over its title for
    the whole title when the row cuts it.
  - **Order.** Within each project, **No project**, and each set of sibling
    subagents, pinned sessions come first. Next come active sessions and
    unread results, together. A session is active if it needs your input,
    is running or [held](../sessions/held.md), or is waiting on something
    that will start its next run, such as a background call or a subagent.
    Both groups are newest first by the last incoming message from you or
    the direct parent agent, or by creation time if that message time is
    unavailable. The remaining sessions are newest first by last activity.
    Opening a finished unread session clears its unread mark as usual,
    but the page keeps it in the same priority group until you switch
    sessions or leave Chat. Its position can still change as other rows
    move; opening a read session does not change its priority.
  - **Unread.** A session that finished, or that waits on an approval or
    a question, while you were away has a dot before its title, and the
    sidebar button a dot while any session has one and the sidebar is
    hidden
    ([unread sessions](../specs/unread-sessions.md)). "Away" is what
    suppresses a push: no client shows the session (or one of its
    subagents) in a visible, focused window used in the last 2 minutes.
    Showing it that way clears the dot in every client; a row's **⋮** has
    **Mark read** and **Mark unread** too. A daemon older than client
    protocol 1.51 keeps no unread sessions.
  - **Pinned.** A row's **⋮** › **Pin** pins the session, and **Unpin**
    lets it go. A pinned session has a pin before its title, stays at the
    top of its list (or project section), above the sessions at work, shows
    in a folded project section, and is listed whatever the filter's date
    says. Pins are the daemon's, so every client shows them; a daemon
    older than client protocol 1.66 keeps none
    ([session pins and filters](../specs/session-pins-and-filters.md)).
  - **Badges** show machines, not runtimes. The `global` attachment never
    counts:
    - nothing else: no badge;
    - one runtime: its machine's badge, then its workspace, as `~/web`;
    - several, all on one machine: the machine's badge, then the
      workspaces, separated by commas;
    - more than one machine: a badge for each machine, in the order the
      session attached them.

    A root session's badges also count where its subagents work: the
    runtimes and workspaces they were given, after the root's own (see
    [Delegating to runtimes](../sessions/delegation.md#badges)). A root
    with only `global` whose subagents work on `labpc` shows `labpc` and
    their workspace. A subagent's row shows its own attachments.

    A machine's badge has its operating system's icon, as on the Machines
    view. A runtime whose machine the daemon does not know counts as a
    machine of its own, under its runtime ID. Each machine keeps one of
    eight colours, chosen from its name, so it looks the same in every row
    and every browser; the dots marking runtimes in the bottom bar and on
    the runtime cards take their machine's colour. The badges have the
    row's second line to themselves, on every row that has them. A machine's name is never cut: when
    the line is too narrow, the workspaces shrink first, down to `…`, then
    give way, and then the last machines give way to a **+N** badge whose tooltip names
    them. The row's tooltip lists every
    workspace with its machine, runtime, and path. A daemon older than
    client protocol 1.7 lists no attachments: the row shows the session's
    directory instead.
  - **New session** opens its runtime cards with only `global` selected,
    and the composer under them (below); the first message creates the
    session with the selected cards and the agent, model, and permission
    mode in the bottom bar.
  - **The tools row.** Above the sessions, a row holds what the filter
    shows as a chip (**7 days**, with how many other filters), which opens
    the filter, then the select button, the magnifier, and the filter.
  - **Searching.** The magnifier turns the tools row into a search box,
    which grows out of it as the other buttons fade: the list shows only
    the sessions whose title holds what you type (any case), in folded
    project sections too, and hides projects with none. **Escape** or
    **×** closes it, shrinking it back into the magnifier.
  - **Filtering.** The filter button opens the filter: in place under the
    button on a desktop (a click outside or **Escape** closes it), and as
    a dropdown above the list on a narrower screen. It chooses how far
    back the list reaches (24 hours, 7 days, the default, 30 or 90 days,
    all time, or **Dates…**: the days from one date to another, both
    included, in the browser's time zone), which agents and which machines the sessions run on
    (any while none is chosen), and, for a daemon without projects, the
    workspace. Pinned, unread, and busy sessions always show whatever the
    date; the agents and machines narrow them too. A dot on the button
    says the filter differs from its default; **Reset** goes back to it.
  - **Owned elsewhere.** A session another cookie process owns opens as a
    read-only snapshot. Its composer says why it can't take a message and
    offers **Fork to continue**, which forks the whole conversation into a
    session of your own.
  - **Renaming.** Click the title in the title bar, or choose ⋮ ›
    **Rename**, and the title becomes a field holding it: **Enter** saves
    and **Escape** (or clicking elsewhere) keeps the old title. In the
    list, hover over a row and choose ⋮ › **Rename** (or right-click it),
    which does the same with the row's title. Empty the field for **Use the automatic
    title**, which goes back to the title the daemon generates (as does
    Enter on an empty field). Every client sees the new title at once.
  - **Deleting.** Hover over a session's row and choose ⋮ › **Delete…**,
    or right-click it (on a touch screen, press the row for about half a
    second and let go; the press never opens the session, scrolling
    cancels it, and it lays out the row's other actions too). A confirmation in the row
    names the session; **Delete** removes it and its subagents from the
    daemon's disk, for good. The daemon refuses while the session tree
    runs, while another cookie process holds it, or when it changed since
    the list showed it; the row then shows the daemon's reason. A deleted
    session leaves every client's list, and a page showing it starts a new
    session. A daemon older than client protocol 1.5 cannot delete, and
    the menu offers no Delete.
  - **Selecting several.** The list's select button (in the tools row)
    turns its header into a selection bar: a click on a root
    session's row selects it or lets it go, **Shift**+click selects the
    rows from the last one clicked, and **Select all** selects every root
    row the list shows (it reads **Unselect all** once they all are). Each
    project's header shows a checkbox that selects all of the project's
    sessions, folded ones included, or clears them; it shows a dash when
    only some are selected. **Mark read** and **Mark unread** mark the
    selection and keep it; **Delete** asks once, naming up to five, then
    deletes each tree as its row showed it. A tree that cannot go (it
    runs, changed since you selected it, or another cookie process holds
    it) is skipped and stays selected, the rest are deleted, and the
    status says what was skipped and why. **Done** leaves select mode.
- **Older sessions.** The sidebar lists the sessions active within the
  filter's date (the last 7 days by default), and every pinned, unread, or
  busy one whatever its age ([where sessions are stored](../sessions/index.md#where-sessions-are-stored));
  a longer date in the filter lists older ones. When the default 7 days
  hold none of their own (only pinned, unread, and busy sessions), the
  list rolls back to the 7 days up to the newest session's last activity,
  and on to now: the summary says **Since** its first day, and the filter
  says why. Choosing a date in the filter ends that. A list the filter
  leaves empty while older sessions exist offers **Change the filter**.
- **Projects.** The sessions sidebar has a section for each project,
  oldest project first, so a new one goes last and the others keep their
  places, then **No project** last.
  - **Headers.** A project's header shows its emoji (a folder when it has
    none) and its name; its tooltip names the runtimes its defaults
    attach. The section's sessions sit indented under it, and a little
    space parts one section from the next.
    Click a header to
    fold or unfold its section; the browser remembers it. A folded section
    still shows its sessions at work: running, or waiting on a producer
    (a goal, a background call, a subagent) to start their next run, but
    not held ones; its unread sessions; and the session the page shows
    (for a subagent, its root), so opening an unread one does not make its
    row vanish. **+**, always
    there, starts a new session in the project. Hover over a header (on a
    touch screen, press it for about half a second) for its pencil, which
    opens the project editor, and its trash. **No project** has only its
    **+**. The folder button beside **New session** makes a new project.
  - **Moving a session.** Hover over its row for its **⋮** (on a touch screen, press the row for half a second), and choose
    **Move to project…**, which lists the projects and **No project**.
    The ⋮ menu holds a row's less frequent actions: it opens under the
    button (a sheet from the bottom on a phone), the arrow keys move
    through it, and **Escape** or a click outside closes it. The session keeps its runtimes
    and agent; its next message sees the project's memory and `AGENTS.md`.
  - **Deleting a project** asks first, saying how many sessions and
    memories go with it; the daemon refuses while one of its sessions
    runs, and the header names the running sessions.
  - **The project editor** opens on the right (filling a phone's screen):
    the name; the emoji; the runtime cards a new session in the project
    starts with, as on New session, with **Use this session's
    attachments**, each selected card with its **Tools** row and a **New
    sessions' skills** list under them, which choose the groups and skills
    a new session in the project starts with (the accent dot marks the
    project's own); the default agent, with its preset, or **None**; the
    project's `AGENTS.md`; and a way to its memory folder. **Save** sends
    the whole change at once; if the project changed meanwhile, in another
    client or on disk, the editor says so and offers **Reload**, which
    drops your edit. Closing with unsaved edits asks first.
  - **Emoji.** The picker lists a few hundred common emoji by category,
    with a search by name; the field below it takes any one emoji, from
    your system's emoji keyboard too, and says at once when what you typed
    is not one. **No emoji** clears it. On a phone the picker rises from
    the bottom.
- **New session.** The page asks *What should cookie work on?* above the
  composer, with one row of chips for what the session gets: **Project**,
  **Runs on** (the machine and the runtimes selected, such as
  `devbox · global + coding`), the **folder** a coding runtime works in,
  and **Tools & skills** (with how many skills are off). Runs on and the
  folder open a panel under the chips that leads with the **Folder**: a
  field with **Browse…**, the folders recently used on that runtime, and
  **No folder** (chat and the daemon's tools only). Choosing a folder
  selects the coding runtime at it. Under **Advanced: runtimes, tool
  groups** are the runtime cards, with a legend of the tool chips (up
  front, searchable, off); the browser remembers whether Advanced is open.
  Tools & skills opens the tool figures and the skills. You draft the first message right
  away: text, files, and the agent, model, preset,
  permission mode, and permission rules, as in any session. There is no
  Start button: **sending the first message creates the session** with the
  selected cards, starting every runtime that is not running (a template,
  such as an ssh runtime, is started then), and the message goes to it.
  Only `global` is selected to start with: such a session has no
  workspace, and hands work that needs files or commands to subagents on
  the runtimes it names (see
  [Delegating to runtimes](../sessions/delegation.md)). The browser
  remembers no selection: each new session starts with `global` alone, or
  with its project's defaults. On a phone the chips sit in rows above the
  composer, which stays at the foot.
  - **Project.** The **Project** chip comes first: the section whose
    **+** you used, else **No project**, and **New project…**, which opens
    the editor and picks the project it makes. A project whose defaults
    attach runtimes prefills the cards with them; left as they are, the
    session is created with the project's defaults. Picking a project also
    gives the bottom bar its default agent and preset, with the agent's own
    model; an agent that is gone, or cannot start a session, leaves the
    usual one, and the status line says so. Everything stays editable, and
    choosing a project never changes a running session.

  The runtimes a session can use show as cards, grouped by the machine each
  runs on, this daemon's machine first.
  - **Groups.** A group's header says its machine, how many runtimes it
    has, how many are ready, and how many cards are selected; click it to
    fold or unfold the group. This daemon's machine, and a machine with a
    selected card, start unfolded; the browser remembers what you fold.
  - **Cards.** One for `global` (the daemon's own tools, MCP servers, and
    memory; selected to start with, and you can deselect it), and one for
    each runtime capability that takes a workspace. Each says whether its
    runtime is **ready**, **starts on use** (the daemon starts it when the
    session is created), or **offline** (a runtime that dials in and is not
    connected), which cannot be selected. Click anywhere on a card to
    select or deselect it.
  - **Workspaces.** A selected card asks for its workspace, suggesting
    the directories this browser opened on that runtime and the ones
    sessions use there, as `~/…`; any path works. A card takes one
    workspace: one machine offers each tool once, so the session reaches
    another directory there by absolute path, and a second coding runtime
    on the same machine is refused on its card. While a field is empty, the
    cards say so and the first message waits, staying in the composer. With
    no coding card selected, the session works in no workspace. Under the
    cards, a line shows where the session will work.
  - **Colours.** Each card has a dot in its machine's colour, the colour
    of that machine's badge in the session rows.
  - **When the session cannot be created.** A runtime that fails to start,
    refuses its workspace, or is offline stops the whole creation: no
    session is made, the cards stay as they were, and the message, with its
    files, goes back into the composer. The daemon's reason shows on the
    card of the runtime it names, which scrolls into view, and a line above
    the composer says so; an error that names no runtime shows in that line
    whole. Change the cards and send again. If the session is created but
    the message is not taken, the session stays and the message comes back
    to its composer, as any refused message does. The page never falls
    back to the daemon's own directory.
  - **Runtimes** in the ⋮ menu points at the cards while a new session is
    composed.
  - **Tool groups and skills.** Each selected card has the same **Tools**
    row as the Runtimes tab, and a card that is not selected says what it
    would bring ("Brings coding, web"). A runtime that is not running shows
    the groups it offered the last time it ran, dotted, with when; one that
    never ran says its tools are known once it starts. Under the cards, the
    up-front, deferred, and off figures, and in a project the choices it
    gives, with **reset to the project's**. Then **Skills**: those the
    selected cards bring (each card's project skills, then the user's and
    the official ones), each with a switch. Both are in the **Tools &
    skills** panel. The session is created with these choices.
- **Subagents.** A session whose subagents wait for you or run shows
  chips on its row's second line, after its chevron and in place of where
  it runs: **✋ N waiting** (for you) and **⟳ M running**, each listing its
  subagents on hover. A click on either acts as the chevron; with one
  subagent waiting, **✋** also opens it. The page reads a session's tree
  only while its row shows chips or subagents, and reads it again as they
  change; until the first read answers, an expanded row says it is reading
  them. A daemon older than client protocol 1.119 does not count a
  session's subagents, so there only the open session's row shows them.
  Subagents have no trash: they go with their root. The tree has two
  states; click a session's chevron or a chip, or the open session's own
  row, to switch between them (clicking another session's row still opens
  it), and the browser remembers the choice for each session:
  - **Collapsed** (the default): no subagents show, only the chips, and
    the one you have open, under its dimmed ancestors.
  - **Expanded:** each subagent on one line, with its mark, its agent, its
    task, and its time; the active ones lead, and the idle and archived
    ones fold behind their counts until shown. The open session's
    subagents nest under their parents, and the chevron before a subagent
    folds its own; another session's are flat, each naming who delegated
    it. Click one to open it.

  A subagent shows the mark a session row would, inline before its
  agent's name: waiting for you, running, held, waiting, or a problem
  with its last run. A finished or idle subagent shows none.
- **Transcript.** Markdown is rendered with any HTML in it shown as text,
  except that a `<br>` breaks the line (in a table cell too) and a
  `<details>` block shows its summary in bold and its text. Links open in a
  new tab, but only `http`, `https`, and `mailto` links; a plain
  `https://…` URL in the text is a link too, but never in code or math;
  images show as links. A GFM alert (`> [!NOTE]`, `[!TIP]`, `[!IMPORTANT]`,
  `[!WARNING]`, `[!CAUTION]`) shows its kind as a title, in its colour. A
  footnote shows its label raised where the text cites it and before its
  definition. A task item's checkbox stands in for its bullet.
  - **Following the end.** While a reply streams, the transcript stays at
    its end, and moves only when what it shows grows (a delta inside a
    folded block moves nothing). Scrolling up in any way (the wheel, the
    keys, a finger, the scrollbar) stops that at once: the view stays where
    you left it until you scroll back to the end, press **Latest**,
    which shows at the bottom meanwhile, or send a message (steered or
    queued too). A session opens at its end; going back to a session
    opened earlier in the tab returns to where you left it.
  - **Opening a session.** A session opens at its newest messages, in the
    display view (long tool results cut until you load them). Until they
    arrive, the transcript shows a skeleton of rows; a session that loads
    quickly simply appears. The title bar and the composer work meanwhile.
  - **Older messages.** Scrolling up reads older messages a page at a time,
    a little before you reach them, and what you are reading stays where it
    is as they arrive. A row at the top of what has loaded shows a loading
    block while a page reads, and also reads a page on a click. A long
    session keeps only the rows near what you are reading on the page (up
    to 240 of them), standing in for the rest with blank space as tall as
    they are, so it scrolls and streams as fast as a short one. Find in page
    (`Ctrl+F`) and printing reach the rows on the page: all of a session of
    up to 240 rows, otherwise those around the view, so scroll up to search
    older messages.
  - **Pinned at the top**, behind one muted line, **Context: prompt, N
    tools, memory**, which opens to them: the system prompt of the session's last run (`system prompt ·
    primary (last run) (42 lines)`; before its first run, the one it was
    created with; for an ACP agent, what cookie gave its session, as
    `appended system prompt · claude` or `system prompt (sent as user
    message) · claude`), with
    `· next: <agent>` when the bottom bar's agent differs, and the tools
    the last model request offered (`tools · 12 available (last
    request)`, or `tools · 12 provided, 40 searchable (last request)` when
    it [deferred](../reference/tools.md#deferred-tools) some), and the
    memory snapshot the first run read. Click one to
    open it: the prompt in monospace with its line breaks and indentation,
    up to 256 lines or 32 KiB, and the tool names as chips, up to 8 KiB of
    names, the provided and searchable ones under their own headings. The
    searchable chips take their group's colour (its name on hover), and
    **[see full prompt]** beside their heading opens the deferred tools
    prompt: every announcement since the last compaction, as the model
    reads it.
  - **What the model reads beyond the conversation** has a collapsed row
    wherever it enters, as in the TUI: AGENTS.md (a run's files as one
    turn, with the instructions around them), a loaded skill, the memory
    snapshot (again whenever it changes), a compaction summary (in its
    frame), the parent's conversation a
    subagent starts from, and an ACP agent's first-prompt context, each
    opening to the exact text the model reads. A reply an interrupt cut
    off quotes the marker later requests follow it with. A tool call's output is followed by what its result
    sent the model beyond the tool's own output: a loop warning, the
    messages the tool emitted, and the marker that stands for the output
    once it left the model's context.
  - **Agent work** folds by default, as in the TUI: each reply's
    thinking and tool calls are one row above the reply, `Working… 42s` while it works, with
    the latest line of its thinking and, smaller, the call running now
    under it, or while no call runs the calls so far (`3 tool calls · 1
    failed`; a line still being written shows once it ends or fills the
    row, and each new line rises into place), then `Worked for 1m 23s · 7 tool
    calls` (`· 1 failed` when calls failed, `Stopped after …` when the run
    was stopped). An open row keeps the hover's colour, and once you
    scroll past it while its work still shows, a copy of it stays pinned
    at the top of the transcript; clicking that copy folds the work and
    brings the row back to the top. While it works, the row spins in place of the
    `working…` line. A run stays one row when something in the background
    interrupts it, such as a background command of the agent's ending.
    Any text the agent writes between calls shows in full: the row before
    it is done and reads `Worked for`, and the work after it folds into a
    row of its own. Text of only ellipses (`…`), as Kimi models write
    between calls, folds into the work.
    A run longer than the history a session opens with folds what is not
    loaded yet into its row too (`Worked for 2h 5m · 40+ tool calls`), so
    the page reads older history to fill the view instead of the run's
    middle, from an **Earlier messages** row above the run while its row is
    closed; opening the row shows the row of history not loaded, which reads
    it as you scroll to it. A page of history here is as many rows as the
    full mode shows for one read, a folded row counting one: the page
    reads on, up to eight reads, until the folded transcript shows that
    many new rows, and the session opens the same way. A page that only
    adds to a row does not count against the five pages read in a row
    with no scroll.
    A [silent reply](../specs/silent-replies.md), an agent's
    `<no_reply/>`, is a folded `No reply` row with its note's first line,
    which opens to the note; in the folded mode it folds into the work
    (`· no reply`), and silent runs with the messages that woke them, such
    as background results, fold into one row (`3 quiet wake-ups · 2m 4s`);
    another agent's message or a subagent's report never folds and splits
    the row.
    The pictures, videos, and PDFs the agent's calls returned to it
    (`read`, `read_artifact`, MCP tools, an ACP agent's own Read) are
    counted on the row (`· 3 images, 1 video, 1 PDF`) and show under it
    as a strip of thumbnails, each file once, filling in as the calls
    return them. The strip is one line: a `+5` tile stands for those that
    do not fit (while the agent works, the oldest, so the newest stays in
    view), and on a phone it scrolls sideways. A thumbnail's tooltip is
    the call that returned it. Clicking one opens it in the media viewer,
    which steps through every picture and video of the strip and names
    the call under the file; **Show call** opens the work at that call and
    flashes it. A PDF opens beside the chat. The strip hides while the
    work is open, where each call shows its own.
    Click the row to open the work. A call waiting for your approval stays
    outside the fold. Settings › Display switches to the
    full transcript, which shows every thinking block and tool call; the
    choice stays in the browser and applies to its other tabs at once.
  - **Code blocks** in a reply have a copy button in their top corner,
    shown while the mouse is over the block and always on a touch screen,
    once the block is complete; it copies the code as written.
  - **Math** in replies and messages, TeX between `$…$` or `\(…\)`
    within a line and `$$…$$` or `\[…\]` on lines of their own, is
    typeset with KaTeX, which the page ships and loads with the first
    formula; until then, and for a formula KaTeX cannot read, the TeX
    shows as written. A displayed formula wider than the reply scrolls
    sideways. Copying a formula copies its TeX. Prices such as `$5 and
    $10` stay text, since a `$` that opens math must touch the formula.
  - **Replies** end with the TUI's footer line, `14:02 · ⚡ 42.1 tps ·
    12.5K ctx · $0.0040`: when it was written, generation speed, the
    context the reply left, and its estimated cost when every request was
    priced, with `· interrupted` when its run was. Only a round's final
    reply has it, once its run ended, and it always shows; a text between
    tool calls, a run still going, and a silent reply have none (an
    interrupted one says `interrupted`). Your
    messages show when you sent them beside their icons, only while
    the mouse is over them. A time from an earlier day carries its date,
    and its tooltip gives the whole moment. A thinking block's line reads `thinking…` while it
    streams, then how long the model thought, as `thought for 12s`.
  - **Tool calls** are one line each until you open them, as in the TUI:
    an icon for the kind of tool (from its presentation hint, never its
    name), the title, the primary argument unless the title names it, and
    the status: a turning circle while running, a check when done, and a
    word with its icon when it failed, was cancelled, or was interrupted.
    While a call runs, its latest progress follows the title. A call
    waiting for your approval says **approve?** on its line, which opens
    the approvals. A running call that can move to the background offers
    **background**.
  - **An open call.** Click a call's line (or press Enter on it) to open
    it, and again to close it. Open, its line wraps to show the whole title
    and argument a closed line cuts short. It shows its arguments under a muted
    **arguments** label, leaving out what the line already says (a block
    or key/value row that only repeats the primary argument or the text
    the title quotes), then its output. Output past 64 lines is followed,
    right after its last line, by "… N more lines (click to expand)",
    which shows up to 1024; then come the block's own notes, such as the
    lines its tool left out (a command's exit code is on its header). The page remembers which
    calls you opened in each session until you reload it.
  - **A delegate call** names the subagent it started with its handle and
    an **open** link; while the subagent runs, the row says whether it is
    thinking, running a tool, or waiting for an approval, with the call it
    runs now and how many it made. It also shows when the subagent is
    between turns waiting on background work, even after the delegate call
    returns. Done and folded, the row quotes the first lines of its
    report.
  - **Output blocks** each have their own view: code highlighted by the
    bundled highlight.js, diffs with the file's line numbers, terminal
    output with its colours, tables, JSON, links, session links, and media
    shown inline.
  - **Images and videos** in messages, replies, and tool output open in the
    media viewer when clicked. It shows the file's size in pixels and zooms
    with the wheel, a pinch, its buttons, or `+`, `-`, and `0` (fit). A drag
    moves the zoomed file, and a double click zooms in or back to fit. With
    the file at its fitted size, a swipe or a drag across it steps to the
    next or the previous file of its group, which slides in from that side.
    Zoomed pixels show crisp rather than blurred. A video plays in the
    viewer, with play and pause (Space), a frame back or forward (`,` and
    `.`), five seconds back or forward (Left and Right), a seek bar, its
    speed, and its sound. Escape, ✕, or a click beside the file closes it.
  - **Cut output** offers its complete content: once its first 64 lines
    are expanded, **Show the complete output** reads what the tool left
    out.
  - **Your messages** show the files they attached. Under each, icons
    **copy** it, **revert** to before it (it and every later turn are
    removed, and its text comes back into the composer), or **fork** a new
    session that ends before it, with its text in the fork's composer.
  - **A finished reply** has the same icons under its footer, always
    shown: **copy** the reply's text, **revert** to the end of the reply
    (every later turn is removed; the last reply has nothing after it), or
    **fork** a new session that ends with it. A
    [silent reply](../specs/silent-replies.md) has none.
  - Every other text the agent wrote (between its tool calls, or while its
    run goes on) has a **copy** icon, and once the run finished **revert**
    and **fork**: they keep the conversation up to that text, with the rest
    of the model turn that wrote it, and the turn ends there as
    interrupted. Its icons sit in the gap under it and show only while the
    mouse is over the text or them; the text has as much room above it, so
    it sits evenly between the blocks around it.
  - A message's icons show only while the mouse is over it (or the
    keyboard is in it). A revert or a fork asks first, in a popover at
    its icon; a revert is refused when another client added to the session
    since. A **compaction** row's **Revert** reverts to before the
    compaction. A session another client owns offers no revert or fork. A
    touch screen shows no icons or times under your messages: a long press
    on a message or a finished reply's text (about half a second; moving or
    scrolling cancels it) opens the same actions in a menu, with when it
    was sent and a reply's metrics; one on any other text of the agent's
    opens a menu that copies that text, and reverts or forks at it once
    the run finished; one on a message the parent agent sent (such as a
    subagent's task) opens a menu that copies it.
    Reply text is not selectable there, except code: a long press on a
    code block or inline code selects it as anywhere else, and the menu's
    **copy** takes the whole reply. See
    [Revert](../sessions/index.md#revert).
- **An ACP agent's commands.** In a session of an
  [ACP agent](../extend/acp-agents.md), typing `/` in the composer lists the
  slash commands the agent offers above it, marked **agent**, narrowed as
  you type the name. Choosing one that takes input puts `/<name> ` in the
  composer for it; one that takes none is sent. The agent's plan shows in
  the transcript as a checklist, its own tool calls name it and fill in
  their arguments as the agent sends them, and its notices show where they
  arrive. A command of the agent's that ran in the background (such as
  Claude Code's background shell) shows a **Background: … ended** row when
  it ends, before the run the end may wake; opening it shows how long the
  command ran, its exit code when the agent says it, and the whole command.
  Until that run starts, or for up to 90 seconds, the row says it is settling.
  A message steered into the agent's running turn stays in the
  strip above the composer until the agent takes it, then shows as any
  message. Every ACP v2 agent can be steered; only a session last run by an
  ACP v1 agent of an earlier build shows the Steer button as "Queue (this
  agent can't be steered)", the message waiting for the agent's next turn.
- **Composer.** One line to start; it grows with what you write up to
  five lines, then scrolls, and shrinks back when you send. The paperclip
  (and on a phone the camera) is inside it at the bottom left, and round
  buttons at the bottom right:

  | The session | The box | The buttons |
  |---|---|---|
  | idle | empty | **Send**, disabled |
  | idle | has text or files | **Send** starts a run |
  | running or compacting | empty | **Stop** cancels it, as Escape twice does |
  | running | has text or files | **Queue** and **Steer** |
  | [held](../sessions/held.md) | either | **Resume**, which sends the text too |

  A `/` word in the composer lists the commands that start with it or
  hold it (the ⋮ menu's, and `/model`): **Up** and **Down** pick one,
  **Enter** or **Tab** runs it, **Escape** closes the list, and
  **Ctrl+Enter** sends the text as a message after all. Text with more
  after the word is a message. Each button's tooltip names its key. The
  keys work like the TUI's:
  - **Enter** sends, steering a running run.
  - **Alt+Enter** queues the message behind the run.
  - **Shift+Enter or Ctrl+J** inserts a newline.
  - On a touch screen (a phone or tablet), the keyboard's return key
    inserts a newline and the Send button sends.
  - **Escape** twice cancels the run, or a compaction in progress: the
    first one only says to press it again, so a stray Escape stops
    nothing. Cancelling stops the run's tool calls at once (see
    [Cancelling a run](../reference/tools.md#cancelling-a-run)).
  - **Up** in an empty composer takes back your newest pending or queued
    message.

  While an input method (for Chinese, Japanese, or Korean) composes,
  Enter and Escape are its own: they accept or dismiss its candidates and
  neither send nor stop. With a sheet, a menu, or the session filter open,
  Escape closes that, never the run behind it.

  Each session keeps its own draft, text and attached files: opening
  another session shows its draft, and coming back brings yours back. A
  new session's draft is kept the same way, its files held in the page,
  until its first message creates the session. A message a session did
  not take goes back to that session's draft, even when another is open.
  The drafts' text, not their files, stays in the tab's session storage, so
  a reload, or a phone discarding the tab, keeps it; sending a message
  clears it, and closing the tab ends it. It never goes to the daemon.

  A status message, such as an error, shows for five seconds as a tip over
  the composer's top left corner, on every width, then dims out. What you
  can already see happen (a cancel, a rename, a reconnect) says nothing
  there; a lost connection has its own banner at the top.

  The **queue box**, the strip at the top of the composer, lists
  everything that waits for the session's model and was not sent to it
  yet, in the order the model gets it, whatever the session's state: your
  steered and queued messages, and what came in for the session (a
  subagent's report, a background call's result, another agent's mail, a
  cron job's or webhook's prompt, a plugin's or runtime's message, the
  goal's reminder, the restart notice). Every row looks the same: a mark
  and a tag for its kind (in the accent when it goes in at the running
  run's next step), and its text.
  - A message of yours, or another client's, has **Edit**, which takes it
    back into your composer (a daemon before client protocol 1.31.0 lets
    only the client that sent it). A queued one also has **Send now**,
    which takes it back and steers it in at the run's next step.
  - Anything else opens whole in a sheet (click its text, or its
    **View**); it cannot be taken back.
  - Only the restart notice has a **×**, which dismisses it: the next run
    goes without it. Other waiting messages cannot be discarded.
  - When a retry's backoff delays the run that takes a row, the row says
    when it starts (`in 2 minutes`).
  - The box shows three rows; with more, the third is `+N more`, which
    shows them all.

  A held session's line at the end of the transcript says why it is held
  (*Interrupted by a daemon restart* after a restart, with the restart's
  power switch, or `Held — stopped by you` with a pause), and **Resume**
  takes the place of Send and Queue until you resume it. The queue box
  lists what the resumed run will take.
- **Commands.** The ⋮ menu in the title bar has the session's commands,
  each by name with an icon and a line saying what it does, and each opens
  a sheet with labelled fields and a main button: **Compact context**,
  **Goal**, **Schedule a prompt** (which opens the job form in
  [Schedules](#schedules) instead), **Add a webhook** (the webhook form, in
  [Webhooks](#webhooks)), **Skills**, **Background calls**,
  **Schedules**, **Webhooks**, **Forwards**, **Runtimes**, **Permission
  rules**, **Usage**, **Diagnostics**, and **Agent preset**. The others
  have their place in the page: the bottom bar picks the agent, model, and
  permission mode; the composer attaches, sends, and stops; and the
  sidebar starts and opens sessions and has the daemon's views. **Goal**,
  **Background calls**, **Schedules**, **Webhooks**, **Forwards**,
  **Runtimes**, **Permission rules**, **Usage**, and **Diagnostics** open
  the session panel at their tab.
- **Approvals.** When a tool call needs an answer, the title bar's amber
  badge says how many wait.
  Open it to approve once, approve for the session tree, or reject. A
  session shows its subagents' approvals and questions too, at any depth,
  so the root shows the whole tree's; a card from a subagent names it, and
  clicking the name opens the subagent.
- **Questions.** An [ACP agent's question](../extend/acp-agents.md#questions-from-the-agent)
  shows as a card above the composer, naming who asks (with *1 of N* when
  several wait), and the transcript's last line says *waiting for your
  answer*; a
  subagent's delegate row says the same. A form lists its fields in order:
  radios for a choice (*No choice* for an optional one), checkboxes for a
  multiple choice and for yes or no, and text, email, URL, date, or number
  boxes, each with its hint and a `*` when required. A choice's free-text
  companion (Claude Code's per-question "Other") is the choice's last
  option, **Other**, with a box for your own answer while it is chosen. **Submit** names the
  first field that does not fit under it and sends nothing until it does;
  **Decline** and **Cancel** answer at once. A page to open shows the whole
  URL with its host in bold and any warning, an **Open** link that only your
  click follows (in a new tab), then **Done**, **Decline**, and **Cancel**.
- **Compacting.** **Compact context** opens a sheet with an optional
  **Focus** (what the summary should keep) and **Compact**. While it
  compacts, the sheet offers **Cancel compaction**, as the composer's
  **Stop** and Escape do, and then says how it went.
- **Goal.** The bar above the composer shows the root session's goal:
  its state, objective (or what it is waiting on or blocked by), elapsed
  time, and requirements met out of the total when there are requirements.
  Only met requirements count. Use **Pause**, **Resume**, or **Cancel goal**
  as the state allows. Pause stops future goal reminders without stopping
  a command that's already running. A blocked goal needs your input; a goal
  waiting on background work can continue on its own.

  Click the bar to open the session panel's **Goal** tab, a bottom sheet on
  phones. It shows the full objective, any blocker or completion evidence,
  and the ordered requirements marked **Pending**, **In progress**, or
  **Met**. A completed or cancelled goal leaves the bar but stays in the tab.
  Start a **New objective** there with the agent and model shown. Goals belong
  to root sessions; read-only views don't offer goal controls.
- **Background calls.** While the session has calls running in the
  background, a bar above the composer lists them. Click it, or use
  **Background calls**, to see how long each has run and stop one; a stopped call
  still reports to the model. An ACP agent's own command, marked "run by the
  agent", has **Forget** instead: it takes a command the agent lost track of
  off the list without stopping it.
- **Permission suggestions.** Open **Permissions › Suggestions** to set
  which broader rules to offer on matching approvals. Suggestions do not grant
  access. A suggestion is one more answer on the approval card, **Always
  allow `<pattern>` in this session**, which approves the call and adds the
  rule for the session and machine. Its pencil opens **Action** and
  **Pattern** to pick a suggested value or type your own; the button follows
  the edit. **Approve once** does not save a rule. Once you answer, the
  card's buttons wait for the daemon to confirm; an answer that doesn't
  arrive says so, with **Retry**. In **Permissions › Rules**, one you accepted is
  marked **You**; one the reviewer created directly is marked **Approval
  agent**, with its reason. Either can be removed there.
- **Dictation.** When the daemon has [voice input](../engine/server.md#speech)
  backends, a microphone sits beside Send; **Ctrl+Shift+Space** in the
  composer starts it too. The first time, the browser asks for the
  microphone. While it records, the composer's row becomes a recording bar:
  × (or Escape) cancels, the clock runs against the daemon's limit, a meter
  shows what it hears, and ✓ (or Enter) stops. The daemon transcribes the
  recording and the words join the end of the draft, to edit and send; or,
  with **Settings › Display › Dictation** set to send them, they go as the
  message at once. When every backend fails, the bar says why each did,
  with **Retry** and **Discard**. It records the browser's compressed format (WebM or Ogg with Opus, else
  MP4 audio), or WAV, which every transcription service reads, when the
  daemon's `[speech] recording` is `"wav"`.
  The recording is never kept. The browser
  offers the microphone only over https or on localhost; on a plain-http
  page the microphone is disabled and says so. A guest of a shared
  conversation who may send can dictate too.
- **Files.** Attach files with the paperclip (the file picker), by dropping them on the page, or by pasting them; on a phone,
  the camera button takes a photo. They upload at once and wait on the
  draft as chips; the × on a chip removes it. While a file goes up, its
  chip says **uploading** with how much is sent and a bar along its foot,
  and its × cancels the upload; Send waits until every upload has
  finished. A new session's files wait in the page and upload once the
  first message has created the session, their chips showing the upload
  in that session's composer; cancelling one sends the message without it.
  A file picked while the page is not connected, as when a phone's picker
  sends the page to the background and its connection drops, keeps its
  **uploading** chip and goes up once the page has reconnected; an upload
  whose connection drops mid-way goes up again on the next one, up to three
  tries.
  - Every file is offered once a model is selected; the camera only for a
    model that takes images.
  - The page reads each file's type from its content, as the daemon does.
    An image, PDF, audio, video, or text file goes up with its own type,
    even when the model does not take it (the status line says why); each
    request sends it to a model that takes it. Content the daemon does not
    recognize, such as an archive, goes up as a file. The model sees a
    file it does not get by its label, `[file report.zip attached to this
    user message · application/octet-stream · 3.2 MB · artifact 5f2c81d0 ·
    not included; use transfer to copy it to a machine you work on]`, and
    can copy it to a machine with `transfer`. Only a file over the daemon's
    25 MB upload limit is refused.
  - A chip says what the model will get, as the daemon answers
    (`attachment.delivery`) for the draft's model or agent and the
    session's runtimes: nothing for a file it gets, **linked** for one it
    sees by its label but can fetch with `read_artifact` or `transfer`, and
    a warning, **model can't read it**, for one nothing it has can read.
    The tooltip gives the reason and the label. The file is still sent.
  - An image too large for the model or the daemon is offered as
    **Downscale and attach**: the page redraws it smaller and attaches that.
    **Dismiss** attaches it as it is, for the model to see by its label.
    Video is never downscaled.
- **Skills.** **Skills** lists the skills you can run, searched as you
  type. Pick one, give its arguments, and run it. Each has a switch: off
  leaves it out of what the agent sees in this session (you can still run
  it), and ↺ resets it to what the agent document or the project gave. The
  tab's count is the skills that are off.
- **Permissions.** **Permission rules** shows the session's rules by action, and
  where each comes from: the agent, the default, or a session override. A
  rule limited to one runtime shows its key as agent documents write it,
  such as `bash@labpc`. Click an effect to override it, the pencil on an
  override to edit it in the form, or the × to remove it. The form takes a
  rule as `action @ runtime`, a pattern, and an effect. The action is any
  name a tool declares (`[a-z][a-z0-9_]{0,31}`), suggested from the
  actions the session's tools and rules use. The runtime is optional: empty
  applies the rule on every runtime, and suggestions come from the
  daemon's runtimes. `message` takes no runtime, so the field
  turns off for it. A name the daemon would refuse is flagged before it
  is sent. While a new session is composed, the same table edits the
  rules it will be created with, previewed against its agent.
- **Working.** While the session runs, the transcript's last line says
  **working…** (or *waiting for your answer*); a view following the end
  keeps it in sight. **Latest** shows only when the transcript scrolls and
  you scrolled up from its end.
- **Bottom bar.** Below the composer (above it on a phone); each part has
  an icon and says more on hover:
  - the agent, the model, and the permission mode, as three chips of one
    shape, each opening its picker. The mode chip has a shield of its own
    for each mode and a short name (the mode's ID in its tooltip); its
    picker lists every mode with its shield, its name, its ID, and what it
    does, checks the current one, and sets the one you click:
    - **Reviewer decides, ask me** (`auto-approve`, the default): the
      approval agent decides; what it won't approve comes to you;
    - **Reviewer decides, else reject** (`auto-approve-n`): the approval
      agent decides; what it would pass to you is rejected;
    - **Reviewer decides, else allow** (`auto-approve-y`): the approval
      agent decides; what it would pass to you is approved once;
    - **Always ask** (`ask`): every ask comes to you;
    - **Allow everything** (`yolo`): every ask is approved at once.

    Deny rules and the loop guard hold in every mode.

    The agent picker lists the [ACP agents](../extend/acp-agents.md)
    runtimes offer with the runtime the draft (or the viewed session)
    would run them on; one that cannot run there (no attached runtime
    offers it, two do, or its runtime is away) is dimmed with why and
    cannot be picked. The model chip names the model and its level
    (`Opus 5.5 · High`) and opens a menu of the models, each with the ID an
    agent document's `models` writes in its tooltip. A search field at its
    top filters them by name, provider, and ID as you type, marking the
    match (on a desktop it takes the keys as the menu opens; ↑ ↓ move
    through the matches and Enter chooses); the models scroll in a list of
    their own, opened at the current one, a cookie agent's grouped under
    their providers when there are several. Pinned at the foot, always in
    view, is the **effort**: a sliding pill of the levels the model or agent offers
    (an ACP agent's effort option, or a model's variants in their order),
    which you drag, click, or step with the arrow keys; it warms in colour
    as the level rises, marks the default, and offers **Reset**. A model
    with only *off* and *on* gets a switch, one with more than seven levels
    a list. Choosing another model keeps the level when it offers it. For
    an ACP agent a choice changes it on the agent (on a new session's
    draft, the values its session starts with; a draft offers what the
    agent last started a session with). **Edit agents** at the foot of the
    agent menu opens the Agents view, and **Edit model providers** at the
    foot of a cookie agent's model menu opens Settings › Providers. Above
    an ACP agent's effort, a
    few chips hold its other options (not its model, effort, or mode,
    which have their places), under an *Agent options* label: a switch,
    such as *Fast mode*, lights when on; a choice shows its value and
    opens its values above the chips. They wrap onto a second line rather
    than run past the menu's edge; an agent with more than eight has the
    rest behind a **+N** chip. **All options**, at the label's right,
    lists every option the agent offers with its values and what each
    does, the current one pressed. On a phone the agent, model, and mode are one
    chip, which opens one sheet with all three;
  - the approvals waiting, when there are any (click to answer them); each
    card shows the call and, when the approval reviewer passed it to you,
    its reason ("The reviewer asks: …", or that its review failed);
  - where the session works, its workspaces under
    their runtimes' homes, after a dot in each runtime's machine's colour (click for
    **Runtimes**; not on a phone).

  The context size and the session's cost are in the title bar's badges.
- **Diagnostics.** **Diagnostics** picks which diagnostic rows the
  transcript shows; the choice stays in the browser.
- **Messages from producers** (goal control and reminders, background-call
  reports, delegation reports, plugins) show as one folded line with their
  summary; click one to read it whole.

### Assets

When an agent shows you files with `<attach …/>` tags
([Assets and attachments](../sessions/assets.md)), each tag is a card
where it is in the reply, and tags next to each other one row. Its images,
video, pages, and documents are a gallery: each its own card, with a
footer of its title and type, laid out by how many there are. An image or
video alone shows large at its own shape and a page or document alone at
a card's size; two share a line; three or more make a grid, three across
(two on a phone).

- **Images, SVG, and video** open the media viewer at the card clicked;
  its arrows, ← and → on an image, its filmstrip, and a swipe step through
  the gallery's images and video. A stored image over 1 MiB and a video
  show the daemon's thumbnail (`artifact.thumbnail`, kept in the browser
  like asset thumbnails), and the file itself is read only when the viewer
  opens it; a stored PDF's chip shows its first page.
- **An HTML page** is a card with a live thumbnail of the page. A click
  opens it in the side panel.
- **A Markdown document** is a card with its first lines. A click opens it
  in the side panel, rendered as a reply is (raw HTML escaped, images as
  links).
- **Audio** is a card with a player.
- **Any other file** is a chip with its type, name, size, and a download
  button.
- **A file waiting for you** (the agent's `read` rule asks) says what it
  is, with *Allow* and *Deny*; **a failed one** says why.

A file's card has *Save as asset* in its corner: choose this session or
the project, and the status line names the new asset's handle.

**The side panel** opens beside the chat on a desktop, and over it on a
narrower window. Its head has the asset's title and handle, *Preview* and
*Source*, *Copy handle*, *Full screen*, *Download*, and *Close* (or
Escape). Drag the divider between the chat and the panel to resize it, or
focus the divider and use the arrow keys; double-click it to go back to the
default width. The browser remembers the width. An HTML page runs there in a sandboxed frame of `viewer.html`,
served with its own policy: its scripts run and it reaches the network,
but its origin is opaque, so it has no access to the page, its storage,
the daemon's token, or the connection.

**Handles.** A handle the agent names in its reply, such as
`asset_3f9a1c2e`, is a chip with the asset's title that opens it as its
card does; text copied across it holds the handle. Each card also has
*Copy handle* in its corner, to give the asset back to an agent.

When an asset is written again, its cards show the new content and say it
was updated; when it is deleted, they say so and no longer open. Links of
the form `#session=<id>&asset=<handle>` and
`#session=<id>&attachment=<sha256>`, which the TUI prints, open the session
on the page's own daemon and the file as its card does.

**The Assets view** lists every project's and every session's assets,
newest first, with the count and size of what it shows. Its filter (the
funnel, with a dot while it narrows the list) chooses a project, no
project, or all, and a level: a session's own assets, those kept for a
project, or both. Chips by kind and a search of titles and file names
narrow further; the list shows 100 rows at a time, with *Show more*. Each
row says where the asset lives (its project, and a session's own its
session, a link to it) and who saved it; open one as a figure, rename,
download, or delete it (after asking).

**Share links.** Every asset card, attachment card, Assets row, and the
side panel has a share button, which opens the share dialog: *Create link*
with an expiry (*7 days* unless you pick *1 day*, *30 days*, or *Never*),
then the link with *Copy*, *Change expiry…*, *New link*, and *Revoke*. An
attachment is saved as an asset of the session first. A shared asset's card
keeps its share button shown, in the accent. The **Sharing** view lists
every live link with its expiry, views, and who made it, and *Revoke all*.
The dialog warns when the link's address looks reachable only privately.
See [Share links](../sessions/sharing.md).

**Share conversation** in a session's ⋮ menu, or in its row's ⋯ or right-click
menu, opens a panel of the conversation's [links that let someone use the session
as a guest](../sessions/sharing.md#sharing-a-conversation): every link with its
*Copy*, *Can send*, *Change expiry…*, and *Revoke*, *New link*, and *Revoke all*.
The guest's page is this one, in a sandbox, with no sidebar and with the session's
setup disabled.

## Managing the daemon

- **Runtimes.** **Runtimes** (in the ⋮ menu) lists the session's attached runtimes with their
  status: **Attach a runtime** searches every runtime's capabilities and asks
  for a workspace when one is needed, **Detach** removes one (the daemon
  refuses while the session runs), and **Retry** restarts a failed
  instance.
  - Under each runtime are the MCP servers its instance uses (from
    `mcp.server.list`, by runtime and workspace): each one's name, state
    (`connected`, `connecting`, `needs_auth`, `failed`, …), tool count, and
    why it failed or what it waits for; a server its runtime shares across
    workspaces (`scope = "runtime"`) is marked `runtime-wide`.
  - **Tools.** Each runtime has a **Tools** row of its
    [tool groups](../sessions/index.md#tool-groups-and-skills) as chips
    (`global`'s holds the daemon's own groups and top-level MCP servers,
    the untouched built-in ones folded into **+N**): plain when on, in the
    accent when deferred, struck through when off, faint when the
    permissions hide it. A dot says who set it: the accent for this
    session, dark grey for its project, light grey for the agent. Click
    one for **On**, **Deferred**, **Off**, and **Reset** (to what the
    layers below give), with its tools and token estimate. Above the
    runtimes, the up-front, deferred, and off figures. The tab's count is
    the groups that are off.
  - The open panel reads the runtimes again as `runtime.changed` and
    `machine.changed` announce changes, and every ten seconds in case a
    notice was missed, and links to the Machines view.
- **Machines.** The **Machines** view shows each machine as a
  card: an icon for its operating system (Linux, macOS, Windows, or a
  generic computer), its name, its runtimes and memories, and buttons to
  rename it, merge it into another (its memories move too), or forget it.
  Under it are its runtimes, each with an icon for how it came to the
  daemon (built in, started from a template, or dialled in), whether it is
  connected (a green dot), pinned (a pin), its platform, its capabilities,
  its MCP servers counted by state (`MCP 1 connected, 1
  failed`) and listed with their state, tool count, and workspace, its
  runtime-scoped ones (`runtime-wide`) and its workspace-scoped ones that no
  workspace has started yet (`starts with a workspace`) included, each
  server's tools by the server's own names under **Tools** (those its
  `include_tools` or `exclude_tools` left out dimmed and struck through),
  the ACP agents it offers, and why it last failed to connect. Each runtime
  is managed there too, its changes written to its `[runtimes.<id>]` table
  in the daemon's `config.toml` and taken by a connected runtime at once:
  - **MCP servers.** **MCP server** adds one to the runtime; each server has
    **Edit** (a new name renames it; a runtime's server says whether it runs
    once for the runtime or once per workspace), **Enable** or **Disable**,
    and **Remove**. Selecting a tool under **Tools** leaves it out or takes
    it back: its exact name goes into or out of `exclude_tools`, or into
    `include_tools` when that is what leaves it out; a tool an
    `exclude_tools` pattern leaves out says so instead.
  - **ACP agents.** **ACP agent** declares one on the runtime (its ID, its
    command as a JSON array, its environment, description, whether it is
    enabled, and whether it
    [searches its own tools](../extend/acp-agents.md#tools-on-demand)); each declaration shows whether a session that attaches the
    runtime can run it now, its command, and its documents, with **Edit** (a
    new ID renames it, and its document when no other runtime declares the
    old ID), **Enable** or **Disable**, **New template** (a document over it
    with `acp.agent`), and **Remove**, which keeps its documents. A document
    opens in the Agents view; **Create document** starts one when it has
    none.
  - **Connect** and **Disconnect.** A runtime the daemon starts from a
    template has **Connect** while it is not connected, which starts it
    now to try that it connects (a failure shows as its reason), and
    **Disconnect** while it is, which stops it until a session, run, or
    delegation needs it again; opening a session does not start it.
    **Disconnect** is disabled, and says why, while a run of a session that
    attaches the runtime or a background call on it is going on. Built-in
    and dial-in runtimes connect on their own and have neither.

  A runtime that is not connected has its name and status dimmed, but its
  MCP servers and ACP agents are edited as a connected one's are, and the
  card says the changes apply when it connects. A runtime that connected
  before and is offline now stays on its machine, under the connected ones,
  with when it was last seen and **Forget**, which drops the daemon's
  record of where it ran (see
  [Offline runtimes](../concepts/machines.md#offline-runtimes)).
  Runtimes that have never connected, such as a template no session has
  used, sit under **On no machine yet**.
  - **Moving a runtime.** Drag it onto another machine's card: with a
    mouse, press anywhere on its row and drag; on a touch screen, hold the
    row for about half a second until it lifts, then drag (moving sooner
    scrolls the page). The card under it is outlined, and dropping it
    there pins the runtime to that machine. A row held and let go without
    moving opens **Move to…**, which each row's **⋯** menu also has (the
    keyboard reaches it): pick another machine, or type a new name to
    create one. **Unpin**, in the same menu, lets a pinned runtime follow
    the machine it reports again. A row's one button is **Connect** while
    its runtime can be started, else **Browse**; its **⋯** menu adds an MCP
    server or an ACP agent, disconnects, moves, unpins, and forgets. A
    machine's own **⋯** renames, merges, or forgets it.
  - **Add a runtime** opens three ways to add one:
    - **Start one over ssh:** a runtime ID, the ssh host, and optionally
      the one directory its workspaces must be under. The page shows the
      `[runtimes.<id>]` template, as in
      [the ssh example](../runtimes/templates.md#example-a-repository-on-another-machine-over-ssh),
      and **Add to config.toml** writes it with `config.apply`. The daemon
      starts the runtime only after a restart, and says so. The page
      refuses an ID the daemon has, and a host or directory that ssh would
      split or take as an option.
    - **Let one dial in:** the `cookie runtime serve --daemon` command to
      run on the other machine (see
      [Runtimes that dial in](../runtimes/dial-in.md)),
      with an optional runtime ID and **Copy**. The daemon's address is
      the page's own unless the page reached it on a loopback address,
      when it is a placeholder. The command carries the daemon's
      [runtime token](../runtimes/dial-in.md), never the token this page
      connected with: it shows as dots until **Show token**, and **Copy**
      takes the real one. A daemon without one shows a placeholder.
    - **Guides:** links to the runtimes, ssh, dial-in, remote access, and
      service guides of the released documentation.
- **Skills.** The sidebar's **Skills** view lists the skills every session
  can use: yours (`~/.cookie-agent/skills/`), then the official ones the
  daemon keeps, each with how to run it (`/greet <name>`), what it does and
  when, its version, where it lives, and whether a skill of the same name
  overrides it, it is for the agent only, it is hidden from the model, or
  its permission asks first or denies. With a session open, **This
  session's** lists that session's skills instead, its workspace's
  included. The search narrows them by name and description, and **Update
  official skills** refreshes the official ones now (`skill.update`) and
  says what changed.
- **MCP servers.** The sidebar's **MCP servers** view lists every runtime's servers with their state,
  tools (with how many its `include_tools` and `exclude_tools` left out),
  and last error. The global runtime's servers can be added, edited,
  enabled or disabled, removed, and kept in your `config.toml`; a coding
  runtime's come from its template. The form takes the tool filters as
  comma-separated patterns (see
  [choosing a server's tools](../extend/mcp.md#choosing-a-servers-tools)).
  **Reconnect** works for any server; it reads **Connect** on one that
  is not running yet, or stopped as no session uses it.
  - A server that needs authorization offers **Sign in** (see
    [Signing in to MCP servers](#signing-in-to-mcp-servers)).
- **Providers.** Settings › Providers lists the catalog's providers, each
  name with its provider ID in small type. Pick one to connect it, or to
  update or disconnect its stored connection; a connected one lists its
  available models, each name with its model ID beside it. Credentials
  are typed into password fields, read once when you connect, and never
  kept by the page; closing the form clears them.
- **Configuration.** Settings › Configuration shows `config.toml` as a form:
  each setting with its key and a control, in sections, and those the file
  sets start open. An unset field shows its default in faint type, and ↺
  removes a key to go back to it. Edits wait in a bar at the foot that lists
  them, for **Apply** or **Discard**. Apply writes only those keys, so the
  file's comments and everything else stay; a value that cannot be one blocks
  it, and an edit the daemon refuses, or a file that changed meanwhile, stays
  to be applied again. The default, small, and utility models open the same
  picker as [Setting up a daemon](#setting-up-a-daemon). **Voice input**
  lists the [transcription backends](../engine/server.md#speech) in the order they
  are tried, each a connected provider or an OpenAI-compatible endpoint with
  its model, name, and time limit; ↑ tries one earlier. A backend's `auth`
  and `headers` are kept as written and changed in the file. The other voice
  settings wait for a backend, and removing the last one removes `[speech]`,
  which turns voice input off. Tables with a panel
  of their own (providers, MCP servers, plugins, runtime templates, and ACP
  agents) are only counted and linked. A key the form has no control for is
  shown read-only in a box, as the file writes it, in its section or under
  **Other settings**. Credentials are masked in the form.
  **Edit the file** opens the whole file to edit and **Apply**: a change the
  daemon refuses stays open with the reason, a document that changed meanwhile
  is reloaded instead, and the file shows as it is, credentials included.
  TOML that does not parse leaves only this. Notes about what the
  configuration names that does not exist yet, such as a delegation target no
  runtime has reported, are listed above the form. **Reload from disk** applies
  edits made by hand, and **Restart daemon** beside it applies what only a
  restart does (see [Restarting the daemon](#restarting-the-daemon)); it is
  highlighted while a change waits for a restart.
- **Restarting the daemon.** <a id="restarting-the-daemon"></a>While the
  daemon's configuration lists parts that only a restart applies, a banner
  across the top says so, such as *Restart needed to apply: plugins,
  runtimes*, with **Restart daemon**. That button, the one in the connection
  panel, and the one in Settings › Configuration ask first: **Restart when idle** (the default) waits until
  no turn runs and every background call has reported, waiting for turns
  sent meanwhile too, and **Restart now (interrupts 2 running turns)** stops the
  running turns and the background calls, counting the sessions the page
  sees running. Cancel or Escape closes the question; on
  a phone it is a sheet at the bottom. Once the daemon accepts, the banner
  says *Restarting when idle… (1 running turn, 2 background calls)* until the connection
  closes, then the page shows its reconnecting bar (*the daemon is
  restarting*) and reconnects on its own. A daemon older than client
  protocol 1.19 shows neither the banner nor the button. See
  [Restarting the daemon](../daemon/persistent.md#restarting-the-daemon).
- **Agents.** The **Agents** view lists the agent documents in a sidebar,
  like the sessions in Chat: the shared agents, then each preset with its
  agents. Each row has an icon for the agent's mode (a robot for a primary
  agent, a person with a gear for a subagent), its ID, its description,
  and **off** when it is disabled or **not applied** when an edit was
  refused. Click one to open it beside the list, on **Resolved**; **Apply** and **Close**
  are at the editor's foot, with **Delete** behind a confirmation. **New
  agent** asks for the document's path (`agents/<id>.md`, or
  `agents/<preset>/<id>.md`), and the ↻ button reloads the documents from
  disk after editing them by hand. Below the documents, **ACP agents on
  every runtime** lists the `[acp.agents]` declarations every runtime but
  `global` offers (see [ACP agents](../extend/acp-agents.md#on-every-runtime)),
  edited as a runtime's own are on its card: **ACP agent** adds one. The
  Machines view shows them on each runtime's card, where **Turn off here**
  leaves one off on that runtime.
- **Memory.** The **Memory** view lists the memories by layer, grouped by machine and
  project, with the files that are not valid memories. Open one to edit it,
  create one at a URL (clicking a layer or group, or a project's **+**,
  fills in its prefix), or delete one. A memory that changed since you
  opened it is never overwritten silently: you choose to reload it,
  overwrite it, or drop your edit. After a save, the status line says what
  the daemon kept in place of your text, when it kept anything.
  - **Projects** are folders, folded until you open one; the browser
    remembers which you opened. A project's trash deletes the project,
    with its sessions, memories, and `AGENTS.md`, after a confirmation
    that counts them, as its header's trash in the sessions sidebar does.
    A daemon older than client protocol 1.8 has no projects, only memory
    folders: there the trash deletes the folder's memories, one
    `memory.delete` each; the files in it that are not memories stay, and
    so does the folder when there are any.
  - **An agent's memory** (`agent://<agent>`) opens as its parts: the
    description and the first keywords (the agent's ID and its mode)
    belong to the daemon and show locked; the other keywords (separated
    by commas) and the memory itself are yours to edit.
- **Schedules.** See [Schedules](#schedules).
- **Plugins.** Settings › Plugins lists each plugin with its state, tools, hooks,
  and why it last failed, and restarts one. A plugin's events show in the
  bottom bar. A plugin with its own pages, such as settings or a sign-in,
  has **Open**, which shows them in a frame of the page (**Plugins** goes
  back, **Reload** loads them again), and **Open in new tab**. The frame
  keeps working in an installed app on iOS, whose new tabs open in Safari
  without the page's sign-in. Pages open only from the daemon that serves
  the page (see [plugin pages](../extend/plugins.md#pages)). A plugin with
  a settings form has **Settings**, marked while a required value is
  missing: its form filled in with what is stored, where a secret that is
  set stays empty and keeps its value unless you type a new one. Saving
  restarts the plugin unless it takes new settings while it runs.
- **Notifications.** Settings › Notifications turns push notifications on
  in this browser and lists every device the daemon pushes to; see
  [Notifications](#notifications).
- **Display.** Settings › Display picks how the transcript shows agent
  work (**Reduced** or **Full**, see [Sessions and chat](#sessions-and-chat))
  and which diagnostics it shows (as **Diagnostics** does); both stay in
  this browser.
- **This browser.** Settings › This browser installs the page as an app
  and forgets the daemon.
- **About.** Settings › About shows this page's version and client
  protocol, the daemon's version, client protocol, and address, links to
  cookie's website, documentation, and GitHub repository, cookie's
  license and the third-party notices, and the [credits](#credits).

## Workspace Usage

**Usage** in the Workspace section of the sidebar shows cost, token usage,
cache hit rates, and reporting coverage across sessions on the connected
persistent daemon. Filter by date, project, or provider, switch the breakdown
between agents, models, and providers, or open a row for details. ACP activity
is listed under the reporting agent’s name. A priced subtotal is not a
bill, and missing telemetry is shown separately from zero. This is not the
**Usage** tab for the current session. See [Usage and Cost](../sessions/usage.md#workspace-dashboard).

## Files

**Files** in the sidebar browses the files of every connected machine,
read live through its runtime ([file browsing spec](../specs/file-browsing.md)).
A chip at the top picks the machine (or, for a machine whose runtimes see
different files, the runtime); on the left are its home, `/`, and the
folders opened there lately. The path bar is breadcrumbs: click its empty
space, or press `Ctrl+L`, to type or paste a path, `~` included. The filter
keeps the names that contain what you type, the eye shows names starting
with `.`, and the column headers sort by name, size, or time. A folder
opens on click; a file shows on the right in the viewer of its kind:
pictures, video and audio with seeking, PDFs, HTML pages in the sandbox
with the files beside them, Markdown with its pictures, and text and code
highlighted (the first 1 MiB, with *Load more* and *Go to end*). Its header
opens it in a new tab, downloads it, mentions its path in the composer,
saves it as an asset of the open session, or copies its path. The address
keeps the place and folder, so Back and a reload return to them.

A session's **Files** tab (its sheet, or the bottom bar's workspace) does
the same on the session's workspaces, the container of a temporary runtime
included. The path a read, write, or edit names in a tool row, and an
attachment's *Show in folder*, open it there.

On a daemon of client protocol 1.115 or later, files can be changed:

- **Select** with a row's checkbox, `Ctrl`/`Cmd`-click, `Shift`-click, or
  `Ctrl+A`; a bar under the path offers Copy, Cut, Download (one file),
  Rename (one item), and Delete. A right-click on a row, or its ⋮, opens
  the same and Open, Copy path, Mention in chat, and Save as asset.
- **New** (`+` in the toolbar) makes a folder or an empty text file, or
  uploads files or a folder. A name is checked as you type: not empty, not
  `.` or `..`, and no `/` or `\`.
- **Rename** (`F2`) edits the name in its row; Enter renames, Esc cancels.
- **Delete** (`Delete`) asks once, naming what goes and from where, and
  removes it for good: nothing goes to a trash. Enter does not confirm it.
- **Copy, cut, and paste** (`Ctrl+C`, `Ctrl+X`, `Ctrl+V`) use the page's
  own clipboard, shown in a bar at the foot with *Paste here*. A paste may
  go to another machine; a cut removes each item from its source only once
  its copy is complete and checked.
- **Drag** rows onto a folder row to move them, or copy with `Ctrl`; between
  machines a drag copies. **Drop** files or folders from the computer onto
  the listing, or onto a folder row, to upload them there.
- **Edit** a text file of up to 8 MiB with the pencil in its preview, or
  `E`: the preview becomes an editor with line numbers, highlighting,
  search and replace (`Ctrl+F`, `Ctrl+H`), and several cursors. **Save**
  (`Ctrl+S`) writes the whole file only if it is still the one that was
  opened; when something else changed it meanwhile, the editor keeps your
  text and offers *Reload* (drop yours), *Compare* (the two side by side),
  and *Overwrite*. *Cancel* (`Esc`) and leaving the file ask first when
  there are changes; a dot on the name marks them. Line endings, a
  byte-order mark, and the last newline stay as the file has them. A
  Markdown file has *Preview*. A new text file opens in the editor.
- **Operations** run in the daemon and keep going when the page closes,
  except uploads: the tray in the bottom corner shows each with its
  progress and Cancel, and *Show* opens where it went. An item whose name
  is taken asks: Replace (Merge for a folder), Keep both (`name (2)`), or
  Skip, with *Do this for the rest*.

## Schedules

**Schedules** in the sidebar opens the daemon's
[cron jobs](../sessions/scheduling.md); a daemon older than client
protocol 1.15 keeps none, and the page hides the icon and the ⋮ menu's
**Schedule a prompt**. The view reads `cron.list` again whenever a job
changes (`cron.changed`), from any client or agent.

- **The list.** Each job shows its name (or the start of its prompt), its
  state (`enabled`, `finished`, `failed 3 times in a row`, `disabled by
  you`, …), its schedule with a plain reading (`0 9 * * 1-5 · every Monday
  to Friday at 09:00`, `once at 2026-10-23 03:00`), the next fire in this
  browser's time with how long until it, the target (the session's title,
  `subagent <title>`, or `new session · <agent>`, then ` · <project>` when
  the new sessions go in a project), and
  how its last fire went. A banner says when the daemon's firing is off
  (`[cron] enabled = false`).
- **A job.** Click a job for its details (schedule, runs counted against
  its limit, delivery, a new-session job's agent, model, project (by name,
  or `no project`), and mode, failures in a row, who made it, and the session an agent made it
  in; the target and that session are links to their transcripts), its
  prompt, its history (newest
  first: when, what the fire did, and **Open session** for the session it
  went to), and its actions: **Edit**, **Disable** or **Enable**, **Run
  now** (a fire now, recorded as `run now`, which counts toward neither
  the run limit nor the failures), and **Delete**, behind a confirmation;
  the sessions a job started stay.
- **The form.** **New** in the view, or **Schedule a prompt** in the ⋮
  menu (for the open session), opens it:
  - **Name** (optional) and **Prompt**;
  - **Schedule**: five cron fields in the daemon host's local time, or a
    delay such as `in 20m`; **Runs**: a whole number, 0 or less for no
    limit, 1 when empty, for cron schedules. The line under them reads what you typed
    as you type, or says why it is not a schedule;
  - **Target**, when creating: the open session (or subagent), or **A new
    session each run**. A job for a session has a **Delivery**: `queue`
    (after the current turn) or `steer` (into the running turn);
  - a new-session job's **Agent**, **Model** (the agent's own models, or
    a pin), **Permission mode** (`auto-n` unless you choose another), and
    **Project** its sessions go in, which editing the job changes too.
    Only you set the model and the mode; an agent's jobs always start in
    `auto-n`. The template takes the open session's agent, the preset in
    use, and the open session's project (the new session's, with none
    open) until you pick another; the daemon attaches what
    `session.create` would;
  - a new-session job's **Thread key** (a time format such as `%Y-%m-%d`
    for one session per day, or a fixed word for one session; see
    [threads](../sessions/scheduling.md#threads)), with a line saying which
    thread the next fire goes to, and a **Thread prompt**, sent as your
    message when a thread's session starts and again after each
    compaction. A job with a thread key also has a **Delivery**, for the
    fires that go into a thread's session;
  - a new-session job's **Session title**, what its sessions are called
    in place of the job's name (the thread key or the time still follows
    it), and **Let the model name each session after its first turn**,
    which leaves them to the [automatic title](../engine/sessions.md#session_title)
    instead.

  The daemon checks the job when it is saved and says what it refused
  under the form.

## Webhooks

**Webhooks** in the sidebar opens the daemon's
[webhooks](../sessions/webhooks.md); a daemon older than client protocol
1.96.0 keeps none, and the page hides the entry and the ⋮ menu's **Add a
webhook**. The view reads `webhook.list` again whenever a webhook changes
(`webhook.changed`), from any client or agent.

- **The list.** Each webhook is a row: an icon for its check (GitHub,
  Standard Webhooks, a bearer token, or none), its name (or
  `Webhook <id>`), a tag only for what its switch cannot say (`no check`,
  `off after 5 failures`), where its events go in words (`→ Deploy watch ·
  queued after the current turn`, the session a link to its transcript, or
  `→ new sessions · primary · one per issue.number`), and how it is doing:
  a dot (green: its last event was delivered; amber: a request was refused
  since; red: its last event failed, or failures turned it off; grey: no
  events yet), its last event, test events included, and when, and its
  last refused request with what that means for its check (`the signature
  didn't match the secret`). Then its switch and a ⋯ with **Edit**, **Send
  a test event**, **New URL…**, **New secret…** (with a check), and
  **Delete…**; a right-click offers the same. An amber note above the list
  says when the URLs work only where the page can be reached, with a link
  to set [`[public] url`](../engine/server.md#public); a banner says when
  receiving is off (`[webhooks] enabled = false`).
- **A webhook's page.** Click a row to open the webhook on a page of its
  own; Back returns to the list. Its head shows its check and target under
  its name, its switch, and its ⋯; under it, **Send a test event** and
  **Copy URL**. New URL, New secret, and Delete ask there first. Three
  tabs:
  - **Setup**: the **URL** and the **Secret** (masked; **Show**, **Hide**,
    and **Copy**), what to do at the sender for the check's preset (for
    GitHub: Settings › Webhooks › Add webhook, the content type, the
    events), and **What happens**: where each event goes, what a new
    session is told first, what its sessions are called, and what comes
    with every event.
  - **Events**: counters for the requests delivered, rejected, filtered,
    and rate-limited (and duplicates and a full backlog once there are
    any), each with its status, its last time, and what it means; refused
    and filtered requests are counted, not kept. Then each event, newest
    first: a dot, what it did (`Delivered · completed`, `Waiting`,
    `Failed: …`), a **test** tag, its time and thread, and its session as
    a link. Click an event for its request: the method and path, the
    headers as a table, and the body, pretty-printed when it is JSON, with
    a copy button. Sending a test event opens this tab.
  - **Rules & limits**: the target, check, delivery, a new-session
    webhook's agent, model, project, thread key, and session title, the
    filter, headers, limits, failures, and who made it, then the prompt
    sent when a session starts and with every event, and **Edit**.
- **Ready.** A new webhook's page opens on a card with its URL and, with a
  check, its secret, each with a copy button, what to do at the sender,
  and **Send a test event**; it stays until **Done** or you leave the
  page. **Show** brings the secret back later.
- **The form.** **New webhook** in the view, or **Add a webhook** in the ⋮
  menu (for the open session), opens it. A new webhook **Starts from**
  **GitHub** (its signature, `issues` and `issue_comment` events, one
  session per issue, the title `Issues`), **Standard Webhooks** (Svix and
  other senders that sign that way), **Bearer token**, or **Anything** (no
  check); a preset only fills fields, which stay editable. Then:
  1. **Name and target**: the **Name**; **Deliver into** the open session
     (or subagent) or **New sessions**, with their **Agent, model, mode**,
     the **Project** they go in (the open session's until you pick
     another, and editable on an existing webhook), **One session per** a
     JSON field, a header, or each event, and the
     **Session title**: what the sessions are called in place of the
     webhook's name, the thread key or the time still following it, with a
     line showing how they read, and **Let the model name it after its
     first turn**, which leaves them to the
     [automatic title](../engine/sessions.md#session_title) instead. Nothing in a title
     is read from requests.
  2. **What the agent is told**: **When a session starts** (the thread
     prompt) and **With every event** (the prompt).
  3. **Who may send it**: the **Check** (none, GitHub signature, Standard
     Webhooks, bearer token, or custom HMAC-SHA256 with its header,
     encoding, and prefix) and its **Secret**, which cookie makes unless
     you choose **Use my own…**.
  4. **Which requests count**: conditions, each a header or JSON field,
     its name, and its values as chips (type one and press Enter); every
     condition must match. **Edit as text** shows them as the lines
     `cookie webhook --filter` takes.
  5. **Advanced**, folded: **Delivery** for a session, or for a
     new-session webhook with a thread key; the **Headers the agent sees**;
     **Events per hour**; **Sessions at once**; and **Failures before
     off**. A blank limit takes the daemon's default.

  The daemon checks the form when it is saved and says what it refused
  under it.
- **In the session list,** a session a webhook started shows the webhook's
  mark before its title; a click opens its webhook. In a transcript, a
  [thread prompt](../sessions/webhooks.md) shows `from webhook <name>` (or
  `from cron job <name>`) above its message, in place of you.

## Forwards

**Forwards** in the sidebar opens the daemon's
[forwards](../sessions/forwards.md). Each row shows the forward's title (or
its route), its kind, its status, its connections and bytes, and when it
ends, with **Open** for a web app, which opens it in a new tab. A click
opens its page:

- **Overview** gives its route, its address with **Copy address** (and
  **Open** for a web app), its status and traffic, who made it, and when it
  ends, with a picker that counts a new expiry from now. A web forward's
  **Share links** lists its links with **Copy** and **Revoke** and makes a
  new one with its expiry; anyone with a link reaches the app. **Delete…**
  asks first.
- **Connections** lists its latest connections, newest first, with where
  each came from, its bytes, and how it ended.

**New forward** opens a form: the kind (HTTP, TCP, or UDP), the machine and
host and port the connections go to, for TCP and UDP the machine, bind
address, and port it listens on (empty picks a free port), a title, and
when it ends. The **Sharing** view lists forward links beside the others.

## Phones

- **Size.** The page works from 360 px wide, in portrait and landscape.
  Buttons are at least 44 px, and long lines in code, diffs, and terminal
  output scroll inside their block rather than the page.
- **Chat.**
  - **Title bar:** the sidebar button, the session's title on one line,
    and ⋮, which opens the session's commands as a sheet from the bottom.
    A subagent's session has **‹** before its title, which goes to its
    parent.
  - **Bottom bar:** one row, above the composer and on its background.
    One chip names the model and opens one sheet with the agent, the
    model, and the permission mode. Every picker, and every sheet of the ⋮
    menu, opens from the bottom.
  - **Status line:** a thin line above the bottom bar, only while
    approvals wait (tap the badge to answer).
- **Two levels.** Each view has a first level, its list, and a second
  level, the item open in it. Each fills the screen; the sidebar button at
  the left of the title bar opens the sidebar from the first level and goes
  back up to the list from the second.
- **The sidebar.** The page opens on it, over a new session (a
  notification's session opens instead). A tab bar at its foot has
  **Chats**, the sessions; **Files**, the Files view (when the daemon has
  files); and **More**, the other views as tiles, Settings, the connection,
  and the theme. The sidebar button shows it again
  as the page, the open session's subagents nested under its row; browser
  Back (Android's Back gesture and button too), the sidebar button in its
  title bar, or choosing a session or a view hides it, and a tap on the
  open session's row switches its tree and leaves it shown. A long press
  on a session's row lays out, as soon as it is held, every action of the
  row under it, two to a line: **Rename**, which makes its title a field,
  **Pin**, **Move to project…**, which lists the projects, **Mark read**
  or **unread**, **Share conversation…**, and **Delete**, then the
  confirmation (each where the daemon offers it), and **Cancel**. A long
  press on a project's header shows its **⋯**, whose menu renames the
  project, changes its emoji, starts a session in it, or deletes it.
- **Back.** Back steps out of the innermost thing open: a sheet, then an
  item open in a view, then the sidebar shown as the page, then a view
  other than Chat, back to the conversation. Only Back from the
  conversation, with nothing open, leaves the installed app.
- **List first.** A view with a list shows the list when you choose it,
  and opens an item only when you choose it there: the agents, the
  Settings sections, the memories, and the scheduled prompts. Skills, MCP
  servers, Machines, and Assets have no list: each opens at once.
- **Agents:** the agent open fills the screen; the sidebar button goes
  back to the agents, and so does browser Back.
- **Other views** fill the screen under the same title bar. A Settings
  section, a memory, or a scheduled prompt open is the second level: the
  sidebar button, or browser Back, returns to the list. A document open
  in a Settings section is a third level, with a back arrow in the title
  bar up to the section. An editor fills the screen with **Apply** or
  **Save** and **Cancel** at its foot. Only Chat has the composer and the
  bottom bar.
- **On its side** (about 844×390), a phone gets the 640 px layout: the
  sidebar shows as the page, and the bottom bar sits beside the
  composer.
- **The on-screen keyboard.** The page sizes itself to what the keyboard
  leaves visible, so the composer and an open sheet stay above it. A pinch
  zoom magnifies the page as it is, rather than fitting it into the
  zoomed view. While
  the composer has focus, the bottom bar steps aside, so only the composer
  (and the status line, when it shows) sits above the keyboard.
- **Home screen.** The page installs as an app; see
  [Installing as an app](#installing-as-an-app).
- **Background tabs.** A phone suspends a tab it does not show. When the tab
  shows again, the page checks its connection, reconnects if the daemon
  stopped answering, and catches up on what happened meanwhile.
- **Reaching the daemon** from a phone takes one of the ways in
  [Forwarding and tunnels](../daemon/remote-access.md#forwarding-and-tunnels). Without
  TLS the token crosses the network in the clear.

## Installing as an app

The page installs to a phone's home screen, or as a desktop app, and then
opens in its own window without the browser's address bar, with the cookie
icon. It still works only while it reaches the daemon: it stores nothing
for offline use, so it always matches the daemon's own build.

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
  Edge.**
  **Install app** opens the browser's install prompt. It is in Settings ›
  This browser and under the connect screen, and on a phone a banner over
  the page offers it once (× dismisses it for good). Chrome offers the
  prompt once the page has been used for a moment; before that, or in a
  browser without one (Firefox), Settings › This browser points to the
  browser's own menu (**Install app**, **Add to Home screen**).
- **iPhone and iPad.** iOS has no install prompt, so the same places say
  how: tap **Share** in the browser's toolbar, then **Add to Home Screen**
  and **Add**. The app iOS adds keeps its own storage, apart from the
  browser's, so the first time it opens it asks for the token: paste the
  link `cookie web` prints into its Token field (the page takes the token
  out of it).
- **Already installed.** Running as an app, the page offers nothing, and
  Settings › This browser says it runs as an installed app.

The app opens at the page's own address without a token and connects with
the token the browser stored when a `cookie web` link was opened. Its title
bar follows the page's theme, the user's choice included.

To uninstall the app, use the platform's own way; cookie keeps nothing
outside the browser's storage for it:

- **Android.** Long-press the app icon, then **Uninstall** (or **App info**
  › **Uninstall**).
- **iPhone and iPad.** Long-press the icon, then **Remove App** › **Delete
  App**.
- **Desktop Chrome or Edge.** Open the app, open its window menu (the three
  dots), and choose **Uninstall**; or open `chrome://apps` (`edge://apps`
  in Edge), right-click the app, and choose **Remove**.

The browser keeps the daemon's token and the page's settings in site
storage even after the app is gone. **Forget this daemon** (Settings ›
This browser, or the connect screen) deletes the token; to clear everything
else, clear the site data for the daemon's address in the browser's
settings.

The page has a service worker, `sw.js`, which installing needs on some
browsers, and which shows [notifications](#notifications). It caches nothing
and passes every request to the daemon, so a
daemon that is not running shows the browser's own error, and a restarted
daemon of a new build serves its own page at once. It never touches the
`/ws` and `/runtime` WebSockets.

## Notifications

The daemon can notify your phone, or any browser, when a session needs you,
even while the page is closed:

- **A session finished.** A root session's run ended (completed or failed)
  and nothing will start another one without you: no subagent, background
  call, plugin, or one-time scheduled prompt is still due to wake it, and
  no queued message is waiting. A recurring scheduled prompt does not hold
  it back. The notification shows the session's title and the start of its
  reply, or the error.
- **An approval, question, or blocked goal needs you.** An approval the
  reviewer handed to you or a question an ACP agent asks can come from
  anywhere in the session's tree. A blocked goal notifies you once when it
  needs your help. It is grouped with the session's other needs-you
  notifications. The `reply` preview includes the blocker; the `status`
  preview does not.
- **The daemon restarts.** *Restarting…* when it goes down for a restart a
  client asked for (every device but the one whose page asked), then
  *Restarted* once it is back, to every device. A daemon started another
  way, by its service manager or a boot, says *Started*. A daemon a TUI
  runs in-process says nothing.

Nothing is pushed for a session a client shows you at that moment: an open,
focused page or app that you used in the last two minutes, or a TUI whose
terminal reports focus. `[notifications]` in `config.toml` turns pushes off,
shows less on the lock screen, and more (see
[Push Notifications](../engine/server.md#notifications)).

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

Once on, **Send test** sends one at once, the field names this device in
the list, and **Turn off** stops them. **Devices**, below, lists every
browser the daemon pushes to, with when it last sent one and why the last
one failed; **Remove** stops another device's. **Turn off** and **Forget
this daemon** both remove this browser from Devices (when the page is
connected) and drop the browser's subscription.

**Uninstalling the app, or clearing the site's data,** ends the browser's
subscription where the platform ties it to the app (an iPhone's Home
Screen app, for one). The push service then refuses the next push, and the
daemon removes the device from Devices. Until a push is attempted it stays
listed. On a desktop or Android, removing the app may leave the
browser's own permission and subscription for the site in place, so
notifications keep arriving in the browser: turn them off before
uninstalling, or **Remove** the device from another client. A browser takes notifications from one
daemon at a time: on a page that connected to another daemon since, Settings
offers **Switch to this daemon**.

**Clicking one** opens its session, in the open page or a new one, on the
daemon the notification came from; an approval or a question opens in its
session, ready to answer. Opening a session closes its notifications. A
daemon the device cannot reach shows the usual connection error.

**What leaves the machine.** The daemon sends each notification to the
browser's push service (Google, Apple, or Mozilla), which delivers it to the
device. It is encrypted for the browser, so the push service sees only its
size and time. The daemon needs outbound HTTPS to reach it; nothing has to
reach the daemon from the internet. No account or registration is needed:
the daemon makes its own key, kept in `push/` in its data directory.

## Signing in to MCP servers

A remote MCP server that wants OAuth shows `needs_auth` in the MCP servers
view, with **Sign in**. It finds that out when it connects, and servers
connect only when a session uses them
([connection lifecycle](../extend/mcp.md#connection-lifecycle)): until
then a server shows `disconnected` (or `stopped`) with **Connect**, which
starts it, and one that wants OAuth then asks for the sign-in. The page is its own redirect: the authorization
server sends the browser back to the page's address with `?oauth=callback`,
for example `https://<host>.<tailnet>.ts.net/?oauth=callback`. The daemon
keeps the PKCE verifier and exchanges the code; the tokens never reach the
page. Only the daemon's own (global) servers can sign in.

- **Sign in** opens the authorization page in a new tab. If the browser
  blocks the tab, the page goes there itself.
- **Coming back.** The tab the authorization server sends back takes the
  code and state out of its address bar at once, then hands the address to
  the tab that started the sign-in and closes. That tab finishes the
  sign-in and says "Signed in to `<server>`" or what went wrong. With no
  such tab open, the tab that came back finishes the sign-in itself and
  opens the MCP servers view.
- **Paste the address you landed on.** While a sign-in waits, the MCP
  servers show it with a field for the address the browser ended on. Use
  it when the sign-in ends somewhere the page cannot continue from: on an
  iPhone, the app added to the home screen keeps its storage apart from
  Safari, so the page Safari opens cannot finish a sign-in the app started.
  It says so and shows the address with **Copy the address**; paste it
  into the app. **Cancel** gives the sign-in up.
- **Refused callbacks.** A sign-in waits 10 minutes in the page (the daemon
  gives up after 5). A callback for one that waited longer, or whose state
  this browser does not know, is not finished.
- **HTTPS.** Most authorization servers send the browser back only to an
  `https` address or to this machine's loopback. On a page served over
  plain `http` at another address, the MCP servers warn and point to
  [remote access](../daemon/remote-access.md); Tailscale Serve (see
  [Installing as an app](#installing-as-an-app)) is the easy way to HTTPS.
  **Sign in** stays, for servers that allow it.
- **A configured `client_id`.** The daemon registers a client for the
  page's address by itself when the server offers dynamic client
  registration. A server configured with `oauth = { client_id = "…" }`
  needs the page's address with `?oauth=callback` among the redirect URIs
  allowed for that client, on the server's side (see
  [MCP](../extend/mcp.md#oauth-for-remote-servers)).

## Asking for a star

Once the daemon has been used for 7 days, the page asks once whether you
would star Cookie Agent on GitHub, in a card over the bottom right of the
transcript ([spec](../specs/github-star.md)).

- **Star as @login** shows when the daemon's machine has a GitHub token
  (`GH_TOKEN`, `GITHUB_TOKEN`, or a `gh` signed in): the daemon stars the
  repository with it. Without one, **Star on GitHub** opens the repository
  in a new tab.
- **Later**, or the card's ×, hides it for 7 days.
- **Don't remind me** hides it for good, and so does **Star**.

The daemon keeps the answer in `~/.cookie-agent/star.json`. It reaches
GitHub only once the card would show, never logs or keeps the token, and
does not show the card at all when the signed-in account already starred
the repository.

## What the page does not do

- **Offer this machine as a runtime.** A browser has no workspace to share.
  The TUI's machine can attach as a runtime that dials in; the page uses the
  runtimes the daemon already has.

## Credits

Settings › About credits what the page is built from, each with its
licence:

- the icons, [Lucide](https://lucide.dev) by Lucide Icons and
  Contributors, under the [ISC licence](https://lucide.dev/license), and
  the brand logos of [Font Awesome Free](https://fontawesome.com) by
  Fonticons, Inc., under the
  [CC BY 4.0 licence](https://fontawesome.com/license/free): inline SVG in
  the page's code (from the `icondata` crate, shown through
  `leptos_icons`), not a web font;
- the interface font, Inter, and the code font, JetBrains Mono, both
  under the SIL Open Font License 1.1;
- code highlighting, highlight.js, under the BSD 3-Clause licence.

It also links cookie's own license and `THIRD-PARTY-NOTICES.txt`: every
crate the daemon and the page are built from, with its version, license,
and source, and the license texts. Both files sit beside the page, and
release archives carry the notices beside the `cookie` binary.

## Hosting the page elsewhere

Every release attaches the page as `cookie-agent-web.tar.gz`. Its files use
relative paths, so any static host can serve them from any path. The page
then fills in a URL on that host, which you edit to name the daemon.

## Building the page

A `cookie` built from a fresh checkout serves a placeholder page.
`scripts/build-web.sh` builds the real one:

- it needs `trunk` 0.21.14 and the `wasm32-unknown-unknown` target;
- it writes the page to `crates/web_assets/bundle/`, which the next build
  of `cookie` embeds;
- it fails when the page, gzipped, is over its budget of 10 MB, a backstop against runaway growth.

The daemon sends the page gzip-compressed to browsers that accept it, under a
Content-Security-Policy that allows only the page's own scripts and
WebSocket connections to daemons.
