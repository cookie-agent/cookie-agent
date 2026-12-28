# Design records

These are the design records behind cookie: what was proposed, what the user
decided, and how it was built. The user guide describes how cookie behaves
now; where a record and the guide differ, the guide is right.

Each record's status is the word on its own Status line: **implemented**,
**partly implemented**, or **draft** (not decided).

## Daemon, protocols, and compatibility

- [Runtimes: daemon, global runtime, and coding runtimes](runtimes.md): implemented
- [Persistent daemon, dial-in runtimes, and runtime capabilities](runtime-capabilities.md): implemented
- [Daemon startup and status](daemon-startup.md): implemented
- [Live engine configuration](engine-configuration.md): implemented
- [Compatibility v1: stable protocols and session history](compatibility-v1.md): implemented
- [Server clock: times by the daemon's clock](server-clock.md): implemented
- [`cookie update`: self-update by channel](self-update.md): implemented
- [Push notifications](push-notifications.md): implemented
- [Voice input](voice-input.md): implemented
- [Asking for a GitHub star](github-star.md): implemented
- [Model configuration simplification](model-configuration.md): implemented
- [Documentation overhaul](documentation-overhaul.md): draft

## Sessions and storage

- [Tree-scoped session ownership lock](tree-ownership-lock.md): implemented
- [Tree-local sessions](tree-local-sessions.md): implemented
- [Store lock retention and contention policy](store-lock-retention.md): implemented
- [Session store locks and durability](store-locks-and-durability.md): implemented
- [Responsive session loading and session storage v3](session-storage-v3.md): implemented
- [Sessions that run forever](forever-sessions.md): implemented
- [Very large sessions: a size figure, and archiving](large-sessions.md): implemented
- [Session settings outside the log, setup resolved live](session-setup.md): implemented
- [Lean session logs: history format 8](lean-session-log.md): implemented
- [History format 6: artifact ownership](history-format-6.md): implemented
- [Artifact ownership and cleanup](artifact-ownership.md): implemented
- [History format 3: an ACP tool's images stored once](history-format-3.md): implemented
- [Restart recovery and the queue box](restart-recovery.md): implemented
- [Held sessions: stopped and failing automatic runs](held-sessions.md): implemented
- [Projects](projects.md): implemented
- [Memory](memory.md): implemented
- [Subagent handles](subagent-handles.md): implemented
- [Agent messaging](agent-messaging.md): implemented
- [Silent replies](silent-replies.md): implemented
- [Workspace usage: cost, tokens, and caching](usage-dashboard.md): implemented

## Runtimes and machines

- [Machines on demand](machines-on-demand.md): implemented
- [Delegating to runtimes](runtime-delegation.md): implemented
- [Temporary runtimes: one runtime per session tree](temporary-runtimes.md): implemented
- [Managing runtimes from clients](runtime-management.md): partly implemented; runtime restart, runtime MCP OAuth, and profiles remain
- [The runtime token](runtime-token.md): implemented
- [Runtime connection history](runtime-connection-history.md): implemented
- [The user's shell environment for runtimes](shell-environment.md): implemented
- [Agent jobs in their own systemd scopes](job-scopes.md): implemented
- [The machine on a tool call](tool-call-machines.md): implemented
- [Streaming large files between machines](streaming-file-transfers.md): implemented
- [Forwards: a machine's web app at the daemon's address](forwards.md): implemented
- [Browsing and managing a machine's files](file-browsing.md): implemented

## Agents, tools, and permissions

- [Permission consolidation](permission-consolidation.md): implemented
- [Consistent tool, parameter, and permission names](tool-naming.md): implemented
- [Approval reviewer: context, caching, and verdicts](approval-reviewer.md): implemented
- [Session tool groups and skills](session-tool-groups.md): implemented
- [Scoped AGENTS.md](scoped-agent-md.md): implemented
- [Agent shortcuts](agent-shortcuts.md): implemented
- [Background tool calls](background-tools.md): implemented
- [Tool output streams and artifact reads](tool-output-streams.md): implemented
- [Reading a background call's output while it runs](live-tool-output.md): implemented
- [Reading every stream, and listing background calls](stream-reads-and-background-list.md): implemented
- [Deferred tool loading in oven-sdk](deferred-tools.md): implemented
- [Deferred tools in cookie](deferred-tools-cookie.md): implemented
- [MCP tool filters](mcp-tool-filters.md): implemented
- [MCP OAuth from the web client](web-mcp-oauth.md): implemented
- [Plugins: tools, hooks, events, and producers](plugins-v1.md): implemented
- [Plugin web pages and settings](plugin-web-ui.md): implemented
- [External producers](external-producers.md): implemented
- [Choosing a subagent's model and effort](delegate-model-effort.md): implemented

## ACP agents

- [ACP agents](acp-agents.md): implemented
- [ACP v2: self-wakes, subagent sessions, and background work](acp-v2.md): implemented
- [ACP v1 agents through a translator](acp-v1-agents.md): implemented
- [ACP agent permissions](acp-permissions.md): implemented
- [ACP agents across several machines](acp-several-runtimes.md): implemented
- [Onboarding with ACP agents](acp-onboarding.md): implemented
- [Tools on demand where a model cannot load them](acp-tools-on-demand.md): implemented
- [Switching agents: handing off conversation context](agent-switch-handoff.md): implemented

## Providers, models, and context

- [Default models, the starter kit, and onboarding](default-models-and-onboarding.md): implemented
- [Fallback lists for the model fields](model-fallback-lists.md): implemented
- [Sign in with ChatGPT](chatgpt-sign-in.md): implemented
- [Native compaction: parallel summaries and default on](native-compaction.md): implemented
- [Cache-aware idle sessions](cache-aware-idle.md): implemented
- [A stable prompt prefix](stable-prefix.md): implemented
- [Stale reasoning and a frozen context](frozen-context.md): implemented
- [Recovering from a thinking-binding mismatch](thinking-replay-recovery.md): implemented
- [Blank assistant text: history, display, and native replay](replay-blank-text.md): implemented

## Automation

- [Goal mode and producers](goal-mode.md): implemented; its goal semantics are superseded by Goal requirements
- [Goals: a checklist of requirements](goal-requirements.md): implemented
- [Cron jobs](cron.md): implemented
- [Webhooks](webhooks.md): implemented
- [The Webhooks view, and titles for webhook sessions](webhooks-view.md): implemented
- [A session's schedules and webhooks](session-schedules.md): implemented

## Assets, attachments, and sharing

- [Assets: files agents give the user](assets.md): implemented
- [Asset thumbnails](asset-thumbnails.md): implemented
- [Opening assets](asset-opening.md): implemented
- [Attachments in assistant messages](message-attachments.md): implemented
- [Attachments: recognition, delivery, and display](attachment-handling.md): implemented
- [Images in long sessions: shrinking, byte limits, and refusals](image-limits.md): implemented
- [Folder artifacts](folder-artifacts.md): implemented
- [Media the agent saw, in folded work](folded-media.md): implemented
- [Share links](share-links.md): implemented
- [Conversation shares](conversation-shares.md): implemented
- [Onboarding: the daemon's address](onboarding-address.md): approved

## Clients

- [Web client and local daemon use](web-client.md): implemented
- [Quiet Ink: a new look for both clients](quiet-ink.md): implemented
- [Web polish: a second pass after Quiet Ink](web-polish.md): implemented
- [UX review of the web app and the TUI (2026-12)](ux-review-2026-12.md): implemented
- [Reduced transcript display](reduced-transcript.md): implemented
- [Full tool headers on open rows](tool-header-wrap.md): implemented
- [Unread sessions and selecting several sessions](unread-sessions.md): implemented
- [Session pins and the session list's filter](session-pins-and-filters.md): implemented
- [The web page opens a session newest first](web-newest-first.md): implemented
- [The web transcript mounts only the rows near the view](web-transcript-virtualization.md): implemented
- [Send feedback: a sent message stays visible until recorded](send-feedback.md): implemented
- [The compaction divider](compaction-divider.md): implemented
- [The web app offline: cached files, cached sessions, and fetching on push](offline-web-app.md): implemented

## Refactors

- [Refactor phase 1: test layout and build hygiene](refactor-phase-1-test-layout.md): implemented
- [Refactor phase 2: dependencies, bindings, CI, and syntect](refactor-phase-2-dependencies-ci.md): implemented
- [Refactor phase 3: module splits](refactor-phase-3-module-splits.md): implemented
