# Changelog

What changed in each Cookie Agent release, for the people who run it,
newest first. Wire changes for authors of clients, plugins, and runtimes
are in the [protocol changelog](reference/protocol-changelog.md).
[Nightly builds](install.md#nightly-builds) carry what is listed under the
next version so far.

## Unreleased

<!-- One line per user-visible change, added in the commit that makes it.
     At release they are sorted into Upgrading, New, Changed, Removed, and Fixed. -->

## 0.4.1 — 2026-12-28

Links that work on your other devices, logos of well-known agents in the web
client, and fixes since 0.4.0. Update with [`cookie update`](install.md#updating);
nothing else needs to change.

### New

- Setting up ends with an optional question: where will you open Cookie from? It gives links a URL that works on your other devices, or for other people, and checks that the URL reaches the daemon; in the web page, in `/onboard`, and in `cookie onboard` with `--page-url`, `--public-url`, and `--public-listen` ([Setting up a daemon](clients/web.md#setting-up-a-daemon)).
- In the web client, the warning that a link opens only where the page can be reached has a **Set up URL** button, also in the Sharing and Webhooks views ([Where links point](sessions/sharing.md#where-links-point)).
- The web client shows the logo of well-known agents, model makers, and providers, such as Claude Code, Codex, ChatGPT, and Kimi, where it had a [generic icon](clients/web.md).
- An approval an ACP agent asks for shows the agent's own reason, such as the safety check in Claude Code that still asks in its bypass mode.

### Changed

- Unread sessions are no longer archived automatically: a result you have not seen stays in the session list.
- `[public] listen` takes effect as soon as it is saved, without a daemon restart ([Public address](engine/server.md#public)).
- The daemon gives back the 80 MB or so that loading a new model catalog leaves behind within a minute, also while agents work.

### Fixed

- After a daemon restart, opening a held session always lists what waits in it, such as the restart notice, above the composer; the list sometimes stayed empty.
- A session that a schedule or a webhook started with an automatic title is named after the job's message; the title was made without seeing it.
- Notifications no longer show the `<attach …/>` tags of a reply that hands you files.
- In the web client, a command or subagent started in the background says **background** in its row; it showed a green check and "done" while it still ran.
- In the web client, the folder button under the message box names a folder once when several machines use the same one.
- In the web client, setting up keeps the current step in sight in its row of steps when the window gets narrower.
- In the TUI, `/onboard` always shows the current step's tab, and scrolls a step longer than the panel.

## 0.4.0 — 2026-12-26

Cookie Agent becomes a daemon that stays on: sessions open from a terminal,
a browser, or a phone, agents work on any of your machines, run on a
schedule or a webhook, remember what they learn, and hand you files and
pages. Claude Code, Codex, and other ACP agents run beside Cookie Agent's
own. Read [Upgrading from 0.3](#upgrading-from-03) before you update:
sessions from 0.3 do not carry over, and several settings changed.

### Upgrading from 0.3

Before you update:

- Update every machine at once. A 0.4.0 daemon refuses 0.3 clients and
  plugins: the client, plugin, and runtime protocols now carry versions that
  are checked when they connect ([Compatibility](reference/compatibility.md)).
- 0.3.0 cannot update itself. Install 0.4.0 once with the
  [shell or PowerShell installer](install.md); from then on
  [`cookie update`](install.md#updating) does it.
- Sessions recorded by 0.3 do not open in 0.4.0: their logs predate
  [the history formats it reads](sessions/index.md#history-formats). Their
  files are left as they are.
- There is no built-in default agent any more. The official agents
  (`primary`, `explore`, `worker`) come from the
  [cookie-agent/agents](https://github.com/cookie-agent/agents) repository
  and run on `default_model`, `small_model`, and `utility_model`. Set those
  with `cookie onboard`, onboarding in the TUI or the web page, or by hand in
  `config.toml` ([Default models](engine/configuration.md#default-models)).

Configuration:

- The workspace layer is gone: `<cwd>/.cookie-agent/config.toml` and
  `<cwd>/.cookie-agent/agents/` (presets and `AGENTS.md` there included) are
  no longer read, and give no warning. Move settings to
  `~/.cookie-agent/config.toml`, agents to `~/.cookie-agent/agents/`, shared
  instructions to `~/.cookie-agent/agents/AGENTS.md`, and repository
  instructions to the workspace root's `AGENTS.md`
  ([config.toml](engine/configuration.md#locations-and-inheritance)).
- The daemon keeps its token as `[server] token` in `config.toml`, writing
  one at its first start, and no longer prints it. Clients on the same
  machine read it from there; a script that read the token from the
  daemon's output must read `[server] token` instead
  ([Persistent daemon](daemon/persistent.md#separate-server-and-client)).
- `[mcp.servers.<name>] lazy` is removed and fails as an unknown field.
  Servers now connect when a session wants them and stop after
  `[mcp] idle_stop_after` ([MCP servers](extend/mcp.md)).
- `[plugins.<name>] command` is now an array holding the program and its
  arguments; `args` and `tool_timeout_ms` are removed and fail as unknown
  fields. A plugin now inherits the daemon's environment, and `env` adds to
  it ([Plugins](extend/plugins.md)).
- `tui.toml`: the `mono` and `high-contrast` themes are removed and fail.
  Use `default`, `dark`, or `auto`, and `NO_COLOR` for output without colour
  ([tui.toml](tui/configuration.md)).

Agents and permissions:

- A permission check that no rule matches now asks instead of being
  denied; only an explicit `deny` denies. An agent that hid an action's
  tools by leaving the action out needs `"*": deny` for it
  ([Permissions](concepts/permissions.md)).
- New defaults apply to every action an agent document names no key for:
  `read` allowed, `write` allowed in the workspace and asked elsewhere,
  `web_fetch` allowed, `bash` and `mcp` asked, and `subagent` denied
  ([Permissions](concepts/permissions.md#rules)).
- Permission actions renamed: `delegate` is now `subagent`, and `webfetch`
  is now `web_fetch`. A document that still names the old action loads, but
  the rule governs nothing; rename it in agent documents, in a skill's
  `allowed-tools` (`Subagent(...)`), and in `cookie run --allowed-tools`.
- The `skill` and `plugin` actions are removed. A `skill` key in
  `permissions` fails the document: choose skills with the `skills` table
  and plugins with `tool_groups` (`plugin:<name>`). In a skill's
  `allowed-tools`, `Skill(...)` grants nothing, and a plugin's tools are
  granted by the action the plugin declares, not `Plugin`
  ([Tool groups and skills](extend/agents.md#tool-groups-and-skills)).
- Plugins built for 0.3 must be rebuilt with the 0.4 plugin SDK: hooks are
  declared by name, results are made with builders, and the provider request
  and response hooks are gone ([Plugin development](development/plugins.md)).

If you ran a 0.4.0 nightly:

- Sessions of [history formats](sessions/index.md#history-formats) 1 to 6 fail
  to open with a clear error and stay on disk, and `cookie sessions upgrade` is
  gone. `crons.json`, `webhooks.json`, and `machines.json` of older versions
  are refused too, and left as they are.
- The first open of each session after the update reads the logs of its
  finished subagents once, so a large one takes longer that time.
- Nightlies from before `cookie update` existed cannot update themselves;
  update once with the installer.
- `[share] url` and `[share] listen` moved to `[public] url` and
  `[public] listen`; the old keys fail as unknown fields
  ([Remote access](daemon/remote-access.md#public-share-links)).
- `[memory] max_file_bytes` is removed and fails; use the per-kind limits
  `user_max_bytes`, `agent_max_bytes`, `machine_max_bytes`,
  `project_max_bytes`, and `overview_max_bytes`.
- `[server] allowed_origins` is removed and fails as an unknown field.
- `small_model` is now the working subagents' model. A `small_model` set for
  approvals and titles still loads but runs the subagents: rename it to
  `utility_model`.
- The permission action `attach` is now `machine`, and `list_runtimes` takes
  no permission.
- A `[runtimes.<id>] command` element containing `{workspace}` is rejected:
  one runtime process serves every workspace now, so drop it.
- A Linux runtime service from the earlier service page read its token from
  `~/.config/cookie-agent/runtime.env`; the token now goes in the unit's
  `--token`, so delete that file. On Windows, delete the
  `COOKIE_DAEMON_TOKEN` user variable with
  `[Environment]::SetEnvironmentVariable('COOKIE_DAEMON_TOKEN', $null, 'User')`
  ([Running as a service](runtimes/service.md)).
- `share_link` takes a web forward as `forward` instead of in `asset`, and
  its `share` permission resource is what is shared, `asset` or `forward`:
  a rule for `share` on `asset` no longer covers forward links.
- `forward_create` is checked as `forward` on `write`, the asset tools'
  word, instead of `create`: rename a `forward` rule on `create` to `write`
  ([Permissions](concepts/permissions.md)).
- A skill's `allowed-tools` grants `Subagent(...)`; `Delegate(...)` grants
  nothing.
- Tool renames agents may have learned: `delegate_subagent`'s `agent_type`
  is `agent`, `list_agents` takes `for: "subagent"`, and `stop_background`
  stops a subagent with `subagent` instead of `job`.
- Refused approvals fail with `permission_denied` and MCP timeouts with
  `timeout`, no longer `execution_failed`.
- `<scheduled_job>` and `<webhook_event>` messages name their job and
  webhook with `cron=`/`webhook=` and `title=`, no longer `id=` and `name=`.
- A session keeps its model, permission rules and mode, tool groups and
  skills, and tree approvals in a `settings.json` beside its log instead of in
  the log; the first start marks the store as history format 9, so an older
  build no longer opens it ([History
  formats](sessions/index.md#history-formats)).
- Client protocol 6.0.0 and plugin protocol 5.0.0 make a run's frozen agent
  snapshot optional and report a session's model, tool exposure, and
  permission mode in its `settings`; update clients and plugins of your own
  along with the daemon ([protocol
  changelog](reference/protocol-changelog.md#600)).
- A scheduled job's or webhook's model pin takes no variant; set its effort
  instead
  ([protocol changelog](reference/protocol-changelog.md)).

### New

#### Agents and ACP agents

- Claude Code, Codex, and other agents that speak the Agent Client Protocol
  run as Cookie Agent agents, on the machine you pick, with their turns,
  tool calls, plans, and questions in the same transcript
  ([ACP agents](extend/acp-agents.md)).
- Set one up in one step with `cookie onboard --acp claude`, or from
  onboarding in the TUI or the web page
  ([The quick way](extend/acp-agents.md#the-quick-way-onboarding)).
- ACP agents get Cookie Agent's tools (memory, schedules, delegation, your
  MCP servers) through an MCP bridge, loaded on demand
  ([The MCP bridge](extend/acp-agents.md#cookies-tools-for-the-agent-the-mcp-bridge)).
- Your permission rules answer an ACP agent's permission requests; what is
  left to ask reaches you on whichever client is open
  ([ACP permissions](extend/acp-agents.md#permissions)).
- Any agent can delegate to an ACP agent like a subagent, and a session
  switched to another agent hands it a summary of the conversation
  ([Switching agents](extend/acp-agents.md#switching-agents)).
- Official agents, `primary`, `explore`, and `worker`, kept up to date from
  their repository; `cookie agents` lists, updates, customizes, turns off,
  and replaces them ([Official agents](extend/agents.md#official-agents)).
- An agent document can inherit another by path, and extend an official
  prompt with `{{default_prompt}}`
  ([Inheriting an agent](extend/agents.md#inheriting-an-agent)).
- Subagents run as background calls and report every turn; `list_subagents`
  groups them by running, idle, and archived
  ([Delegation tools](reference/tools.md#delegation-and-skills)).
- `send_message` reaches sessions in other trees by their full ID
  ([Agent messaging](reference/tools.md#agent-messaging)).
- An agent can end a turn with `<no_reply/>`, which tells the user nothing
  and folds the turn, for checks that found nothing new
  ([System prompt](reference/system-prompt.md)).
- Goals track their requirements, and the agent can set a goal itself and
  must finish it explicitly ([Goal mode](sessions/goals.md)).
- The approval reviewer keeps one cached conversation per session, shows
  its reason, can grant a temporary read of a directory, and suggests rules
  to save ([The approval reviewer](extend/agents.md#the-approval-reviewer)).
- On models that support it, tools are loaded on demand through
  `tool_search`, which keeps the prompt small and cached
  ([Deferred tools](reference/tools.md#deferred-tools)).
- `delegate_subagent` takes a `model` (any connected model, or
  `default_model`, `small_model`, `utility_model`; an ACP agent's own value)
  and an `effort` from 0 to 100 laid over the model's own levels; its result
  says what the subagent started on, and `list_subagents` shows each one's
  model and level
  ([agents](extend/agents.md#choosing-a-subagents-model-and-effort)). A
  delegated session can now be picked onto any live model.
- `list_agents` now also lists the models its agents can take: every native
  model once, grouped by provider under what `default_model`, `small_model`,
  and `utility_model` point to, and each ACP agent's own model values ([tools
  reference](reference/tools.md#list_agents)).
- The [terminal](clients/tui.md) and [web](clients/web.md) clients name a
  session's deleted agent above the message box, with a button that opens the
  agent picker; for a subagent the note points to `read_subagent_result` or a
  new delegation instead.

#### Machines and runtimes

- Tools run in runtimes: the daemon runs one on its own machine and reaches
  others ([Runtimes](concepts/runtimes.md)).
- Runtime templates start a runtime on another machine over ssh, or with
  any command ([Runtime templates](runtimes/templates.md)).
- A machine behind a firewall can dial in to the daemon with
  `cookie runtime serve`, using its own runtime token
  ([Runtimes that dial in](runtimes/dial-in.md)).
- Run a runtime as a systemd service, a launchd agent, or a Windows task
  ([Running as a service](runtimes/service.md)).
- Runtimes are grouped into machines, which you can rename and regroup with
  `cookie machine` or from the clients ([Machines](concepts/machines.md)).
- One session works across machines: `attach_machine` brings a machine in,
  and every tool call names the machine it ran on
  ([Machine tools](reference/tools.md#machine-tools)).
- `transfer` copies files and folders between a session's machines
  ([`transfer`](reference/tools.md#transfer)).
- A root session can send its subagents to work on other runtimes
  ([Delegating to runtimes](sessions/delegation.md)).
- Temporary runtimes: one process, such as a container, per session tree,
  stopped when idle and removed with the session
  ([One runtime per session tree](runtimes/templates.md#one-runtime-per-session-tree)).
- Forwards reach a TCP or UDP port of one machine from another, or a web
  port through the daemon, with share links ([Forwards](sessions/forwards.md)).
- Browse, edit, upload, and move a machine's files from the web page's Files
  view and the TUI's `/files` ([Files](clients/web.md#files)).
- Runtimes start processes in the user's login shell environment, and on
  Linux run agent jobs in systemd scopes of their own, so one job killed
  for memory does not take the daemon with it
  ([config.toml](engine/configuration.md)).
- Each runtime has its own MCP servers and ACP agents, managed from the
  machines views ([MCP servers and ACP agents](runtimes/tools.md)).

#### Sessions

- One daemon keeps the sessions of every directory, and a session opens
  newest first, loading older history as you scroll up
  ([Sessions](concepts/sessions.md)).
- Projects group the sessions of one body of work, with their own
  `AGENTS.md`, memory, default agent, and machines; `cookie project` and
  `cookie --project` ([Projects](concepts/projects.md)).
- Held sessions: stopping a session, or runs that keep failing, hold its
  automatic runs until you resume it, and sessions a daemon restart cut off
  are held and marked ([Held sessions](sessions/held.md)).
- Archive sessions and subagents, by hand or when idle, and open them again
  from the Archived list ([Archived sessions](clients/tui.md#archived-sessions)).
- Rename, pin, and delete sessions; unread sessions are marked, and the
  lists put sessions waiting for you first.
- Steer a running turn or queue a message from any client, and take back a
  waiting message into your own composer
  ([Steering and queueing](clients/tui.md#steering-queueing-and-the-pending-strip)).
- Revert or fork at the end of a reply or before a compaction; forking at a
  message lets you edit it in the fork ([Revert](sessions/index.md#revert)).
- Native provider compaction beside the summary, in-stream compaction on
  OpenAI Responses, and compaction of idle sessions before their prompt
  cache expires ([Compaction](sessions/compaction.md)).
- Move a running tool call to the background, run `bash` jobs in the
  background, and read a background call's output while it runs
  ([Background calls](reference/tools.md#background-calls)).
- Attach files, images, video, and audio from any client; a model that
  cannot take a file gets a label it can read the file through
  ([Attaching media](sessions/media.md)).
- Turn tool groups and skills on, off, or deferred per session or per
  project ([Tool groups and skills](sessions/index.md#tool-groups-and-skills)).
- A workspace usage dashboard of cost, tokens, and caching across sessions,
  and each session tree's size on disk
  ([Usage and cost](sessions/usage.md#workspace-dashboard)).

#### Memory

- Memory: notes about you, your agents, your machines, and your projects
  that later sessions see or search, on every machine
  ([Memory](concepts/memory.md)).
- Agents keep it with the memory tools, under the `memory` and
  `memory_write` permissions; root runs use it by default
  ([Memory in sessions](sessions/memory.md)).
- Read and edit memories in the TUI's `/memory`, the web page's Memory
  view, and `cookie memory` ([`cookie memory`](clients/cli.md#cookie-memory)).
- `[memory] enabled = false` turns memory off for every run
  ([config.toml](engine/configuration.md)).

#### Automation: schedules, webhooks, notifications

- Schedule a prompt once after a delay or on a cron schedule, into a session
  or a new one; agents schedule their own follow-ups with the cron tools
  ([Scheduling prompts](sessions/scheduling.md)).
- Webhooks: a URL that wakes an agent, with signature checks and filters;
  `cookie webhook` and the clients manage them ([Webhooks](sessions/webhooks.md)).
- Thread keys send the fires of one job or webhook about the same thing,
  such as one issue, to one session.
- Push notifications tell your browser or phone when a session settles or
  an approval waits ([Notifications](clients/web.md#notifications)).
- `cookie daemon restart`, or a restart from a client, waits for running
  turns, and a scheduled prompt missed meanwhile still runs if the daemon is
  back within `[cron] missed_grace`
  ([Restarting the daemon](daemon/persistent.md#restarting-the-daemon)).
- The cron and webhook tools take a `model` and an `effort` in a `new` target,
  as `delegate_subagent` does, and a job's or webhook's template keeps them as
  one model field that you and agents both write, resolved at every fire
  ([scheduling](sessions/scheduling.md), [webhooks](sessions/webhooks.md)).
- The cron job and webhook editors in the web app and the terminal UI now pick
  a model from a list (the agent's own, `default_model`, `small_model`,
  `utility_model`, or a model key) and an effort level by name, and lists,
  `cookie cron show` and `cookie webhook show` read them as `small_model ·
  medium`, never as a number; `cookie cron` and `cookie webhook` take `--level
  <NAME>` ([Scheduling](sessions/scheduling.md#a-job),
  [Webhooks](sessions/webhooks.md), [CLI](clients/cli.md)).
- The web app's service worker now reads a notified session's new events as
  the push arrives, with a ticket in the push for that one session that lasts
  as long as the push can arrive and is sent in a header, not the URL, and
  keeps them in the browser, so opening the notification shows the turn it
  announced even with no network or while the daemon does not answer; the
  daemon gains a `/push-events/` route for it ([Web
  client](clients/web.md#notifications), [Push
  notifications](engine/server.md#notifications)).

#### Sharing and assets

- Assets: files, pictures, videos, and pages an agent gives you appear as
  cards where the reply attaches them, and stay in the Assets view
  ([Assets](sessions/assets.md)).
- Pictures and videos open in a viewer you step through; pages and
  documents open at full size.
- Share links: a public URL for an asset or a folder, with an expiry, that
  you can revoke ([Share links](sessions/sharing.md)).
- Conversation shares: a guest link to a live session, where the guest works
  with your agent and machines
  ([Sharing a conversation](sessions/sharing.md#sharing-a-conversation)).

#### Clients: web, phone, TUI, CLI

- A web client served by the daemon; `cookie web` prints its address
  ([Web](clients/web.md)).
- The web page installs as an app and has a phone layout
  ([Phones](clients/web.md#phones)).
- Dictate into the web composer when the daemon has voice input backends
  (`[speech]`).
- Math typesets in both clients, and Markdown gains footnotes, `<details>`,
  and links from plain URLs.
- A new look in both clients, the TUI's frameless conversation included.
- TUI: a reduced transcript that folds each run's work, a session sidebar on
  wide terminals, a compact layout under 100 columns, and Ctrl+F to find
  text ([Terminal UI](clients/tui.md)).
- Several clients on one session share its model, approvals, and queue;
  each session keeps its own draft.
- Agents can ask you questions, answered from any client
  ([Questions](clients/tui.md#questions)).
- Edit `config.toml` from `cookie config`, the TUI's `/config`, or the web
  page's settings form; most changes apply at once
  ([Changes while the daemon runs](engine/configuration.md#changes-while-the-daemon-runs)).
- `cookie update` replaces the binary with the newest release on its
  channel ([Updating](install.md#updating)).
- `cookie daemon status` says what a starting daemon is busy with, and
  clients connect while it starts
  ([`cookie daemon status`](clients/cli.md#cookie-daemon-status)).
- Clients show everything the engine adds to the model's input, such as
  `AGENTS.md` and compaction summaries, in the model's exact words.
- A compaction shows as a divider that says what the model continues from
  (the provider's native window or the summary) and opens the summary as a
  card; while it runs, it shows each job, the time, and **Cancel**
  ([Compaction](sessions/compaction.md)).
- The [web client](clients/web.md#updating-cookie) offers updates on the
  daemon's release channel and lets you install one and choose when to restart
  ([update checks](engine/server.md#update), client protocol 5.3.0).
- The web app now keeps its own files on the device, so an installed app opens
  without a network or while the daemon does not answer, waits for the daemon
  on its connect screen, and connects by itself once it is back. The page and
  its daemon stay on one build: a page opened from kept files that finds the
  daemon on another build updates and reloads once ([Web
  client](clients/web.md#installing-as-an-app)).
- The web app now keeps the session list and your most recent sessions in the
  browser (unencrypted; **Forget this daemon** deletes them), so a launch
  shows them while it connects, or while the daemon does not answer, and a
  kept session reads only what came after its copy ([Web
  client](clients/web.md#sessions-kept-on-the-device)).
- The client protocol (4.8.0) can resume a session from a cursor or else read
  its newest window, and the daemon tells clients an id of its data root: what
  a client needs to keep recent sessions on the device ([protocol
  changelog](reference/protocol-changelog.md)).

#### Providers and models

- Sign in with ChatGPT as a built-in provider
  ([ChatGPT](extend/providers.md#chatgpt)).
- `default_model`, `small_model`, and `utility_model` set the models of the
  root agent, the working subagents, and approvals and titles, each with a
  fallback list ([Default models](engine/configuration.md#default-models)).
- Models without tool calling are listed as unavailable to agents that use
  tools, with the reason ([Unavailable models](extend/providers.md#unavailable-models)).
- Refresh model lists from the web page and the TUI.
- Root sessions use a one-hour rolling prompt-cache marker, and OpenAI
  providers accept a 12-hour cache TTL ([Prompt caching](extend/providers.md#prompt-caching)).

#### Plugins, MCP, and skills

- Plugin protocol 5 and its SDK: hooks declared by name with an error
  policy, events chosen by type pattern, and a Python reference plugin
  ([Plugin development](development/plugins.md)).
- Plugins can serve pages and settings forms in the web page
  ([Plugins](extend/plugins.md)).
- MCP servers take `include_tools` and `exclude_tools`, reconnect when they
  drop, and can be hosted once per runtime; sign in to them from the web page
  ([MCP servers](extend/mcp.md)).
- Official skills kept up to date; `cookie skills list`, `update`, and
  `check` ([Skills](extend/skills.md)).
- A guide to giving agents a browser ([Giving agents a browser](extend/browser.md)).

#### Security and permissions

- The daemon can listen beyond loopback and serve TLS with `--listen`,
  `--tls-cert`, and `--tls-key` ([Remote access](daemon/remote-access.md)).
- Dial-in runtimes use a runtime token separate from the clients' token
  ([Runtimes that dial in](runtimes/dial-in.md)).
- A permission rule can be limited to one runtime, and a leading `~` means
  that runtime's home ([Rules for one runtime](concepts/permissions.md#rules-for-one-runtime)).
- Session rules, agent documents, and defaults merge into one rule list,
  edited in the `/permissions` table
  ([How the levels combine](concepts/permissions.md#how-the-levels-combine)).
- `[approval] default_mode` picks a new session's permission mode
  ([config.toml](engine/configuration.md)).
- The web page is served under a content security policy
  ([Security](daemon/security.md)).

### Changed

- Plain `cookie` opens the TUI on a daemon already running on this machine;
  `--standalone` runs the engine in-process as before
  ([`cookie`](clients/cli.md#cookie)).
- Approvals wait until you answer them, instead of expiring after 30
  seconds, unless `[approval] timeout_ms` is set.
- Tool output previews show up to 500 lines or 12,800 bytes, keeping the
  first and last 100 lines of longer output (`[tool_output]`).
- Requests send `x-opencode-session`, `session-id`, and `thread-id` headers
  by default.
- `AGENTS.md` context comes from the daemon's user folder, the project, the
  workspace root, and the folders the agent works in
  ([AGENTS.md context](extend/agents.md#agentsmd-context)).
- Tools renamed: `webfetch` is `web_fetch`, `get_subagent_result` is
  `read_subagent_result`, and `read` and the other paging tools count lines
  from 1 ([Tools](reference/tools.md)).
- The system prompt stays the same through a session, so the prompt cache
  keeps hitting; changes are announced to the model instead.
- Claude variants are effort levels: budget-only models offer `high` and
  `max`, and `budget-min` is gone.
- The TUI's session list shows the last 30 days by default, and the web
  client's the last 7; pinned sessions always show.
- Stored sessions record a [history
  format](sessions/index.md#history-formats). From 0.4.0 on, later versions
  keep reading them.
- The documentation is reorganized; links to 0.3 pages under `guide/` no
  longer resolve.
- Refusals and errors tell the model what happened and what to do next: a
  denied call names the action, resource, and rule; an expired or cancelled
  approval no longer reads as the user's refusal; Claude Code and Codex get
  the same plain text as cookie's own agents
  ([Tool call failures](reference/tools.md#tool-call-failures)).
- An agent that takes over a session after a switch reads the earlier work
  as a session summary, the same text for cookie's agents and ACP agents,
  instead of being told the context ran out.
- A subagent run that failed, was stopped, or was interrupted tells its
  parent why (the error and its kind, who stopped it, a daemon restart) and
  quotes its last message, marked as not its result;
  `read_subagent_result` gives the reason in a `<reason>` element and
  always returns the latest turn's text, never an earlier turn's answer
  ([Agents](extend/agents.md#subagent-tools)).
- A new session tree starts in
  [`auto-approve-y`](concepts/permissions.md#modes-and-approvals) unless
  `[approval] default_mode` says otherwise; existing sessions keep their mode.
- A session whose [agent](concepts/agents.md) was deleted no longer switches
  to the default agent. It waits, held as `agent_missing`, keeps the messages
  you send it, and runs them once you pick another agent or the agent comes
  back; meanwhile it gets no automatic title and `/compact` is refused.
- A subagent whose agent was deleted no longer switches to the default agent:
  messages and resumes to it are refused with a note to read its result and
  delegate a new subagent, a restart that cuts off its run reports it to its
  parent as failed, and [scheduled jobs](sessions/scheduling.md) and
  [webhooks](sessions/webhooks.md) that target a session whose agent was
  deleted record the fire or event as failed.
- Between runs, a session's permissions, tools, and `/compact` follow its
  [agent's](concepts/agents.md#context-an-agent-gets) current definition
  instead of the one its last run started with.
- An edited model list or [default
  model](engine/configuration.md#default-models) reaches open sessions at
  their next run; a session keeps its model, falls back along the new list,
  and says so when its model is gone.
- A model you pick for a session now runs first and keeps the rest of its
  agent's [fallback chain](extend/agents.md) behind it, in order, instead of
  dropping the models listed before it.
- A [revert](sessions/index.md#revert) puts the session's model, and its
  agent, back to the ones the last kept run ran on; its permission mode,
  rules, and tool groups stay as they are, as before.
- Later runs of a [scheduled](sessions/scheduling.md#a-job),
  [webhook](sessions/webhooks.md), or
  [subagent](extend/agents.md#choosing-a-subagents-model-and-effort) session
  resolve its job's or call's model and effort again, so an edited
  `small_model` reaches them; sessions from before history format 9 run each
  model's default level after their first run.
- A subagent's model picker in the [terminal client](clients/tui.md) lists its
  agent's current models, its own model first, instead of the ones the
  subagent was created with.
- A run's start no longer copies its agent, model list, and internal agents
  into the session's log, and the system prompt is written only when a run
  composes a different one, so session logs grow less per run. A new session
  and a subagent's reservation no longer copy the agent either: a subagent
  records only its depth limit and the models it inherited from its parent.
- Each root session now gets its own [ACP agent
  process](extend/acp-agents.md#in-the-clients), so Stop can end an
  unresponsive agent without interrupting other sessions (runtime protocol
  1.26.0).
- A report from an ACP agent's background subagent now shows the same way as a
  native subagent's, in every client, whether it arrives while the session is
  idle or during a turn: a report row from that subagent, linked to it, filed
  as a report in the queue box and in the approval reviewer's context, instead
  of a plain message or "started work on its own" (client protocol 4.12.0,
  plugin protocol 4.5.0, [protocol
  changelog](reference/protocol-changelog.md)).
- A compaction now summarizes memory with the rest of the conversation: it no
  longer takes a new memory snapshot, and the memory turn leaves the model's
  context with what the summary replaces. Sessions compacted before keep their
  memory turn ([Memory](sessions/memory.md#what-the-model-sees)).
- Cookie now remembers when a provider rejects an [in-stream
  compaction](specs/chatgpt-sign-in.md) item and uses the written summary for
  later requests.
- After [in-stream compaction](specs/chatgpt-sign-in.md), Cookie now sends the
  written summary if a model variant change or a replay reset would otherwise
  leave out the earlier conversation.
- Long sessions with many images no longer lose the earlier thinking and the
  prompt cache past 20 images: images are sent as a copy of at most 2000 px a
  side, a request keeps its images within 18 MiB, and the oldest images are
  removed only when a provider refuses a request for its images, which also
  gives the per-provider image counts instead of 20 for every model ([image
  limits](specs/image-limits.md); client protocol 5.2.0, plugin protocol
  4.7.0).
- When the provider drops the earlier thinking from a request, the "earlier
  thinking no longer sent" row now says the reason it gave, such as
  `prefix_binding_mismatch` (client protocol 5.1.0, plugin protocol 4.6.0,
  [protocol changelog](reference/protocol-changelog.md)).
- The [terminal](clients/tui.md) and [web](clients/web.md) clients no longer
  keep the whole history of a session you leave open. Once a finished run
  leaves them holding a lot of it and you are at the end, they let go of the
  oldest runs, and scrolling up loads those again, as it does in a session you
  just opened.
- A shell call whose command is too long for its title no longer shows the
  command twice in its header: the title cuts it with `…`, and clients
  recognize titles that older runtimes cut without one. An open call whose
  argument block shows the command in full keeps its header to one line ([Web
  client](clients/web.md)).
- Web settings: "Compact at" shows its number beside a choice of `% full` or
  `tokens left`; the number box no longer shrinks to nothing ([Web
  client](clients/web.md)).
- The [custom provider guide](extend/providers.md#provider-fields) and
  endpoint errors now show the loopback URL a provider needs. The `cookie
  config set` example uses `endpoint`.
- An unknown model override now names the provider and model and explains how
  to recover, including when [ChatGPT](extend/providers.md#chatgpt) has no
  model list yet.
- A fresh `cookie run` now explains how to [set up an agent](quickstart.md)
  with `/onboard`.

### Removed

- The workspace configuration layer, `<cwd>/.cookie-agent/`.
- The built-in default agent, replaced by the official agents.
- The `skill` and `plugin` permission actions.
- The MCP server setting `lazy`.
- The TUI's `mono` and `high-contrast` themes.
- The plugin hooks on provider requests and responses.

### Fixed

- An interrupted model turn keeps the reply it had streamed so far.
- Choosing a model without tool calling no longer fails the first message.
- A request Anthropic refuses for an outdated thinking block is retried
  without the earlier reasoning.
- Parallel calls to one MCP server no longer wait on each other.
- A session keeps its model and fallback chain when the model lists change.
- A session whose metadata cache cannot be read rebuilds it from its log.

#### Sessions

- A message sent just as a run ends no longer runs ahead of one already in the
  [queue](clients/web.md#the-queue-box).
- Taking a [queued message](concepts/clients.md) back while the next run is
  starting now stops it from running.
- Edit and Stop now return [queued messages](clients/web.md#the-queue-box)
  with their attachments to the right session’s draft, even if you switched
  sessions.
- [Archiving a session](sessions/index.md) or checking a subagent’s last
  answer no longer reads every earlier run.
- A [session](engine/sessions.md#archiving) interrupted while unarchiving can
  be opened again after a restart.
- Deleting an [archived session](reference/protocol.md#delete) now checks that
  the session still matches the history you confirmed.
- Deleting a [project](reference/protocol.md#projects) now counts and removes
  its archived sessions too.
- After an interrupted [permission change](reference/protocol.md#permissions),
  the next change no longer makes the session unreadable on restart.
- A late background summary no longer replaces a newer [manual
  compaction](sessions/compaction.md).
- After a failed write, retrying no longer loses the next record from [session
  history](engine/sessions.md#restart_recovery).
- Artifact cleanup keeps files used by [archived
  subagents](engine/sessions.md#archiving), even when another process archived
  them or an archive index is unreadable.
- Removing the last reference to an image now lets cleanup reclaim its
  [model-size copy](specs/image-limits.md) too.
- New [model-size copies](specs/image-limits.md) of photos now keep the
  orientation recorded by the camera.

#### Speed, memory, and disk use

- The daemon uses less memory. A subagent that stopped after repeated failures,
  a stop or a restart no longer stays loaded because messages wait for it, and
  freed memory goes back to the system while agents run, not only when all are
  idle.
- Opening a [session](sessions/index.md) again no longer rereads the full
  history of its large finished subagents, and
  [archiving](engine/sessions.md#archiving) it no longer loads that history
  into memory.
- A finished background call, a subagent's report, and the first approval
  review of a subagent no longer read a long [session](sessions/index.md)'s
  whole log, which took seconds each in a very long one.
- A session the daemon only reads, such as a subagent you view or a session no
  client has resumed since a restart, saves what its log folds to after the
  first read, so after an upgrade its later opens no longer read its whole log
  again each time ([Where sessions are
  stored](sessions/index.md#where-sessions-are-stored)).
- The record of which files a long [session](sessions/index.md)'s log refers
  to, `.artifact-owners`, no longer grows with every mention of the same file,
  so opening such a session and cleaning up its files read less.
- A [session](sessions/index.md) with hundreds of subagents writes far less to
  disk as they finish: its list of them is rewritten only when a subagent
  changed, not each time one leaves memory, and no longer waits for a disk
  sync.
- Requests that open the same paged-out [session](sessions/index.md) at once,
  such as a client subscribing to it while another resumes it, read its log
  once between them instead of once each, which took seconds apiece on a large
  log.
- Opening or resuming a session no longer loads every finished background
  subagent of its tree that already reported, or that ended with a silent
  reply, reads its whole log, and pages it out again, which made each open in
  a large tree take seconds and sometimes wait the full 5 seconds for
  delegation recovery.
- The journal the session list reads is compacted once it grows past a few
  megabytes, instead of only when a month ends, so the first listing after a
  daemon start late in a busy month no longer parses tens of megabytes of it
  ([Where sessions are stored](sessions/index.md#where-sessions-are-stored)).
- The [terminal](clients/tui.md) and [web](clients/web.md) clients let go of a
  subagent once its run ends, unless it is open or its warning shows in the
  transcript, so a session left open while it delegates hundreds of subagents
  no longer keeps each one in memory.
- [Archiving](engine/sessions.md#archiving) a subagent no longer gets slower,
  and holds up other sessions' writes longer, with every subagent of its
  session archived before it.
- The [terminal](clients/tui.md) and [web](clients/web.md) clients show a
  finished subagent without resuming it, and the daemon takes it over with the
  first message you send it, so opening many subagents of a large session no
  longer queues each open behind the others for many seconds.
- Opening many subagents of one session at once no longer has each of them
  read every index of the session's [archived](engine/sessions.md#archiving)
  subagents.
- The [archiving](engine/sessions.md#archiving) sweep no longer loads every
  idle subagent still waiting to be archived back into memory once a minute,
  rewriting its session's subagent list for each.
- Scrolling further back through [long sessions](clients/tui.md) keeps reading
  one stretch of history at a time.
- Scrolling up just after opening a [long session](clients/tui.md) shows older
  messages without first loading the whole log.
- Loading a cut tool result in a [long session](clients/tui.md) shows the
  whole output without first reading the whole log.
- Checking [usage](sessions/usage.md) from several clients at once no longer
  blocks a daemon worker while a large session loads.
- The [terminal](clients/tui.md) and [web](clients/web.md) clients use less
  CPU when tools return large results.
- Typing and streaming replies in the [terminal client](clients/tui.md) stay
  responsive with thousands of sessions in the sidebar.
- [Finding text in the terminal](clients/tui.md) no longer copies the whole
  transcript with every keystroke and redraw.
- Loading a large [session list](sessions/index.md) no longer blocks activity
  updates while reading a month of history.
- Forking an open [root session](sessions/index.md) no longer stops writes to
  unrelated sessions while the fork is saved.
- Saving a new [session](sessions/index.md) before an upload no longer blocks
  writes in other sessions.
- On a slow disk, [session writes](specs/store-locks-and-durability.md) no
  longer queue behind a reviewer log sync or a waiting artifact cleanup.
- Saving a large session list for [offline
  use](clients/web.md#installing-as-an-app) pauses the web app for less time.
- The [web app](clients/web.md#installing-as-an-app) reuses the browser’s
  cached files instead of downloading them twice on first load.
- The [web app](clients/web.md#installing-as-an-app) frees cached conversation
  data from memory as old sessions leave the recent list.
- The [web app](clients/web.md#installing-as-an-app) no longer keeps an unused
  callback in memory each time it reads or saves a cached session.
- Starting a slow [runtime](concepts/runtimes.md) no longer makes other
  runtimes wait to open.
- A slow [MCP sign-in](extend/mcp.md) no longer holds up changes to unrelated
  servers during OAuth discovery.
- A slow [MCP reconnect](extend/mcp.md) no longer blocks edits to unrelated
  servers or configuration reloads.
- Checking [plugin status](extend/plugins.md#status-and-restarts) no longer
  waits for a settings save to reach disk.
- Listing [forwards](sessions/forwards.md) and accepting connections no longer
  wait for changes to be written to disk.
- Other [ACP agents](extend/acp-agents.md) no longer wait for a large tool
  list to be hashed before they can call tools.
- A slow runtime rechecking a tool call no longer holds up [approvals and
  permission edits](engine/approval.md) in other sessions.
- Looking up [ACP agent options](extend/acp-agents.md) no longer waits for
  other agents’ options to be written to disk.

#### Agents and ACP agents

- A message sent to a subagent whose delegation still waits for a free slot no
  longer starts it without its task: the message waits, the subagent reads it
  with its task, and `send_message` says it has not started yet
  ([Agents](extend/agents.md)).
- A [silent reply](specs/silent-replies.md) on a background subagent’s first
  turn no longer wakes its parent.
- A subagent's ACP agent that starts a turn on its own and does nothing in it,
  such as Claude Code compacting its context, no longer sends the parent an
  empty `<subagent_report>` ([Agents](extend/agents.md)).
- [ACP terminal output](extend/acp-agents.md) preserves characters split
  across two chunks.
- Deleting a session clears its [ACP background
  commands](extend/acp-agents.md) so they no longer keep the agent running or
  block an idle restart.
- Stop now interrupts [ACP agent](extend/acp-agents.md) startup and session
  setup instead of waiting for the agent to answer.
- A crashed [ACP agent](extend/acp-agents.md) no longer leaves the run waiting
  on a child process that inherited its output, and oversized responses end
  the run with an error.
- When two [ACP agents](extend/acp-agents.md) choose the same subagent ID,
  their subagents and messages stay in the right session.
- Each [ACP agent](extend/acp-agents.md) now gets its own tool bridge even on
  separate instances of the same runtime, and failed session opens release
  their bridges.
- A failed `memory_read` no longer lets the agent overwrite a
  [memory](concepts/memory.md) it has not seen.
- A daemon killed while saving an agent in a preset folder no longer leaves a
  temporary file there that keeps the configuration from loading
  ([agents](extend/agents.md)).
- Deleting an agent whose file is a symbolic link (one kept in a dotfiles
  folder, say) now removes the link and leaves the file it points to, instead
  of deleting that file and leaving a dangling link that kept the
  configuration from loading ([agents](extend/agents.md)).
- Corrected the [agent guide](extend/agents.md#agentsmd-context): put
  workspace instructions in `<cwd>/AGENTS.md`, not
  `<cwd>/.cookie-agent/agents/AGENTS.md`.

#### Machines, tools, and forwards

- On Linux, full swap alone no longer triggers or keeps the [low-memory
  warning](engine/machines.md#when-memory-runs-out) on screen.
- The [transfer limit](engine/machines.md#transfer) and its error message now
  explain that a folder is counted as a tar archive, including headers and
  padding.
- [`detach_machine`](reference/tools.md#detach_machine) now refuses to detach
  either end of a running transfer and lets unrelated background jobs on other
  machines continue.
- [`transfer`](reference/tools.md#transfer) keeps the machines shown to the
  model even if you rename them while it replies.
- [`transfer`](reference/tools.md#transfer) now merges read-only source
  folders and refuses file–folder conflicts instead of deleting the existing
  item.
- Extending a [forward](sessions/forwards.md) in one cookie process now
  prevents another process from deleting it at its old expiry.
- Two cookie processes on one data folder no longer undo each other's changes
  to [forwards](sessions/forwards.md).
- Files and folders the [`write`](reference/tools.md#write) tool creates now
  get the usual permissions under your umask instead of being readable by you
  alone, and a file it replaces keeps its permissions whatever the umask.

#### Automation and sharing

- Short [cron and webhook histories](engine/automation.md) no longer let jobs
  overlap or webhooks exceed `max_concurrent` by forgetting an active run.
- Double-clicking Schedule or Create webhook in the [web
  app](clients/web.md#schedules) no longer creates two jobs or webhooks.
- A revoked [share link](sessions/sharing.md) stays revoked when another
  cookie process uses the same data folder, and a change to a link that cannot
  be saved (a full disk, say) no longer takes effect.

#### Web client

- When you switch machines in Files, the [web app](clients/web.md#files) and
  [TUI](clients/tui.md#files) show the new machine even if the previous
  runtime is still connecting.
- Pasting the `cookie web` link into a tab already showing the [connect
  screen](clients/web.md#the-connect-screen) now connects and removes the
  token from the address bar.
- The web app rejects [attachments](clients/web.md#attaching-files) over 25
  MiB before reading them into memory.
- When several [attachments](clients/web.md#attaching-files) need a decision,
  the web app now asks about each file in turn.
- Switching sessions while the [web app](clients/web.md#attaching-files) reads
  a file or decodes an image now cancels that attachment instead of putting it
  in the wrong draft.
- In [Settings → Configuration](clients/web.md#managing-the-daemon), edits
  made while Apply is saving stay in the form for the next Apply.
- In [Files](clients/web.md#files), opening a different file with E or Enter
  now asks before discarding unsaved changes.
- Sending another message after reloading the [web
  app](clients/web.md#the-connection) offline no longer loses earlier messages
  waiting to send.
- In the web app, a session that was archived while the page was away
  (reconnecting, or opened from a link or from what the browser kept) now
  turns into its Archived page instead of showing its old conversation
  ([Archiving](engine/sessions.md#archiving)).
- The "earlier thinking no longer sent" row now shows before the message a run
  answers when the cause came before it (a memory or instructions change, a
  model switch), instead of between the message and its reply ([Stale
  reasoning](reference/events.md#stale-reasoning)).

#### Terminal and command line

- A stop signal during [TUI startup](clients/tui.md#starting-the-tui) no
  longer leaves the terminal in raw mode while Cookie checks the background
  color.
- In the [terminal composer](clients/tui.md#composer), one Ctrl-Z undoes a
  paste over selected text.
- A [daemon](daemon/persistent.md#separate-server-and-client) keeps running
  and can restart even if its supervisor closes the output pipe after reading
  the ready line.
- [`cookie daemon restart`](daemon/persistent.md#restarting-the-daemon) keeps
  the port chosen for port zero, so clients can reconnect.
- [`cookie run`](clients/cli.md#selection-and-limits) respects the configured
  default agent and its permissions. If that agent cannot run, the command
  asks for another agent instead of silently starting a different one.
- If [`cookie run`](clients/cli.md#exit-codes) cannot write its final output,
  it exits with 1 rather than 5, which means setup failed before the run
  started.
- On Unix, Ctrl-C at a credential prompt in [`cookie
  connect`](clients/cli.md#cookie-connect) or `cookie onboard` restores
  terminal echo.
- [`cookie mcp auth`](clients/cli.md#cookie-mcp-auth) exits after the browser
  finishes authorization without waiting for Enter.
- Interrupting [`cookie run -`](clients/cli.md#prompt-input) while it reads
  the prompt now stops it without opening the output file or starting a
  session.
- [`cookie memory`](clients/cli.md#cookie-memory) no longer mistakes a memory
  URL for the daemon address, and [`cookie mcp`](clients/cli.md#cookie-mcp)
  accepts `--url` and `--token` after the subcommand too.

#### Models

- A request that OpenAI refuses with only "Request blocked." is
  [retried](engine/models.md#model_retry) up to twice before the run fails or
  moves to the next model.
- A tool call that an OpenAI Responses provider marks incomplete, such as one
  cut off by the output limit, no longer runs ([models](engine/models.md)).
- Gemini rate limits that name a delay are now
  [retried](engine/models.md#model_retry) after it instead of failing over at
  once as an exhausted quota.
- When an OpenAI Responses model refuses, its refusal is now shown as the
  answer and kept for the next request ([models](engine/models.md)).
- Switching to a [model](engine/models.md) without reasoning support no longer
  fails because an earlier answer included thinking.
- Ordinary model failures and overloads now use separate [retry
  budgets](engine/models.md#model_retry), including for internal agents.
- A model's own variants (a custom model's, or ones added to a catalog model)
  now keep the order `config.toml` writes them in, instead of alphabetical, in
  the effort pickers and in the effort scale of `delegate_subagent` and jobs
  ([providers](extend/providers.md#variants-and-inheritance)).

#### Plugins, MCP, and skills

- When [plugin settings](development/plugins.md#settings) are saved during a
  restart, the plugin now receives the latest values.
- Restarting a [plugin](extend/plugins.md#status-and-restarts) that stops
  reading events no longer hangs beyond its shutdown grace.
- A failed [MCP server](extend/mcp.md) can no longer offer tools again before
  it reconnects.
- Renaming an [MCP server](extend/mcp.md#tool-names-and-permissions) no longer
  silently drops it, and conflicting server names are rejected before saving.
- [`cookie skills update`](extend/skills.md#official-skills) now reports when
  skills could not be loaded and retries on the next refresh even when nothing
  new was downloaded.
- An invalid [official skill](extend/skills.md#official-skills) index entry no
  longer deletes the last good cached version.
- A file such as `.DS_Store` beside the [skill
  directories](extend/skills.md#discovery-and-precedence) no longer prevents
  startup.

## 0.3.0 — 2026-09-24

The first release with Windows builds, agent presets, and agent-to-agent
messaging.

- Windows builds for x86_64 and ARM64, with a PowerShell installer.
- Agent presets: `agents/<preset>/<name>.md` defines a team of agents.
- `send_message` lets agents in a session tree message each other, under
  the `message` permission and `[messaging]`; it replaces `steer_subagent`.
- Goal mode, with a goal bar in the TUI.
- Subagents are addressed by short handles.
- `AGENTS.md` context, switchable with `[agent_md]` and per agent.
- Images and video in tool results reach models that take them.
- Tool output is streamed and kept, for the model to read back page by
  page; tools run in parallel.
- Permissions deny by default, and the `webfetch` tool fetches web pages.
- Breaking: sessions are stored per tree, the daemon prints a token for
  each run instead of writing a token file, `steer_subagent` is removed,
  and the TypeScript protocol bindings are no longer generated.

## 0.2.0 — 2026-08-20

The first release.

- The interactive TUI and the headless `cookie run`.
- Providers from models.dev, with a connect panel and model variants.
- Agents with action-keyed permission rules, live permission modes, and
  the approval reviewer.
- Subagent delegation in the background, with steering and resume.
- Session revert and fork, search, compaction, and usage and cost.
- MCP servers, with OAuth for remote ones.
- Skills, and plugins over the extension protocol with a Rust SDK.
- Linux and macOS builds with a shell installer.
