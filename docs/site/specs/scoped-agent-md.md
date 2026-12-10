# Scoped AGENTS.md: daemon user, workspace, and directory instructions

**Status:** Root ownership and the runtime prepared-call discovery/fetch contract are implemented. The daemon does not opt in to nested discovery yet: permission filtering, mutation holds and durable scoped delivery are still planned. Applies to Cookie's native root sessions. An ACP harness keeps its existing behavior, including when it calls a Cookie tool over the bridge.

## 1. What changes

Move the default and preset instruction files from each workspace to the daemon user's agent directory. Keep the Cookie project's own instructions and each workspace's root instructions. Below the workspace root, load plain `AGENTS.md` on the first relevant file access, never by scanning the tree. This brings instructions into the model's context before its first change, without loading unrelated subtrees or repeating the same body across checkouts.

Before phase 1, the daemon supplied `~/.cookie-agent/projects/<id>/AGENTS.md`. Each workspace supplied `.cookie-agent/agents/<preset>/AGENTS.md` if present, otherwise `.cookie-agent/agents/AGENTS.md`, then its own `AGENTS.md`. All are root context. In particular, the `global` attachment label on the daemon's project file does **not** mean a user-wide file.

### Proposed lookup, general before specific

```text
Daemon user's ~/.cookie-agent/               (one lookup, not one per machine)
├── agents/AGENTS.md                         retained at compaction: default
├── agents/<preset>/AGENTS.md                retained: replaces default when present
└── projects/<id>/AGENTS.md                  retained: additive, if session belongs to project

Each attached coding instance's workspace/   (independent, even for the same repo)
├── AGENTS.md                                retained at compaction
└── <subdir>/
    ├── AGENTS.md                            summarized away; re-read on first access in scope
    └── <deeper-subdir>/AGENTS.md             same, at arbitrary depth
```

Use the configured daemon user directory wherever the example says `~/.cookie-agent`. No preset, or no file for the selected preset, selects the shared default. Never concatenate default and preset. The selected daemon user file applies without a project or a runtime. Reserve exact `AGENTS.md` at the shared and preset levels in agent document discovery: it is plain instruction text, not an authored agent ID or a frontmatter document. Do not relax validation of other files. Preserve the existing preset selection and effective agent semantics.

This is a location change, not a fallback search. Do not copy, delete, or migrate user files automatically. Document that the operator moves the shared/preset texts they want to the daemon home, and that per-repo instructions go in the workspace tree. Never auto-discover the old workspace `.cookie-agent/agents/` subtree, even as nested instructions. Distinguish the daemon user source, daemon project source, and runtime workspace sources in history, model input, and diagnostics. An existing session's frozen prefix does not get rewritten.

## 2. Eligibility, scope, and trust

- Keep `[agent_md].enabled` and the native root agent's `agent_md` override. No new setting. Do not introduce instruction discovery in delegated/internal sessions; inherited or forked history retains its existing semantics. ACP has no opt-in, no new context RPC, no nested reminders and no held writes, even over the Cookie bridge. Do not change the ACP harness's own file discovery or use the new source paths to inject instructions into its prompt.
- Only the built-in coding `read` of a **file**, `edit`, and `write` trigger nested lookup. For a new file use its target parent. For `web/api/src/x.rs`, collect `web/AGENTS.md`, `web/api/AGENTS.md`, `web/api/src/AGENTS.md`, in that order, if present. A rule applies within its own directory tree on that machine, not to siblings or other machines. More specific guidance comes last for that path. Reading an instruction file explicitly must not duplicate its body in the model input.
- No directory listing, shell parsing, search, MCP, transfer, ancestor walk above the workspace, filename aliases, imports, or glob rules. Absolute paths inside a workspace behave like relative ones. Outside paths, symlink escapes (including instruction-file symlinks), and non-regular files must not yield instruction text. Resolve against the runtime filesystem, not daemon path conventions. Recheck containment on open, including paths with missing suffixes or a changed symlink.
- Root admission retains its existing policy. For *nested* context, check the target call's permission **and** the ordinary `read` permission on each candidate before requesting its contents. A denied read is not a source of text or filesystem metadata. Do not implicitly treat `ask` as `allow`: in v1 skip ungranted optional context, leaving explicit `read` available through normal approval. A disabled mechanism performs no nested probing. These instructions do not grant permissions. Do not present nested files to the approval reviewer as project-wide policy.

## 3. Runtime contract

The runtime owns path resolution and file bytes; the daemon owns permissions, model delivery, and history. Apply the same contract in process and over spawned, SSH, and dial-in runtime connections. No new model-facing tool.

1. **Root context.** Keep `runtime/context` for the workspace root. A new daemon asks for root-only lookup on peers that support it; use an additive opt-in/negotiated mode so an old daemon talking to a new runtime keeps the old response. On a legacy runtime, use the existing RPC and admit only its workspace-root entry/diagnostics, never its workspace preset/default as a substitute for daemon-owned files. Legacy peers cannot guarantee root-only I/O or per-file errors; diagnose a failed legacy lookup rather than reverting to old policy. Older peers remain root-only for nested-discovery purposes.
2. **Candidate paths.** Extend `tool/prepare` with an optional native-daemon request flag and each successful prepared result with optional `agent_md_candidates`. No request flag means no discovery. Each candidate is a workspace-relative `AGENTS.md` on the resolved target's ancestor chain (not the root), ordered outermost first. A candidate does not assert existence: no stat/read of the instruction files to produce this list. The daemon binds candidates to the particular connection, instance, and `prepared_id` and derives the ordinary read resource for that machine. Other tools/peers need not support this feature.
3. **Selective fetch.** New daemon → runtime request `tool/context { prepared_id, paths }`, only on supporting peers. `paths` is a subset of that prepared call's candidates. Reject unknown/consumed handles, invalid or unrelated paths; never expose a general arbitrary-path read RPC. Fetch does not consume or execute the call. Return ordered `agent_md` entries (relative source, byte length, UTF-8 content) and `skipped` diagnostics. Missing files are normal. Apply the existing 2 MiB per-file cap; skip oversized content in full, report unreadable/invalid sources without dumping their bytes. Bound both requests and responses within transport limits; split a long chain into bounded requests as needed. A protocol/read failure is not proof of an empty chain; surface it, and do not silently execute a first-touch mutation on an unresolved fetch error.
4. **Delivery.** Do not combine instruction text with the file bytes, truncate it as ordinary tool stdout, or insert a user turn between a tool call and its required results. Deliver a provenance-labeled scoped reminder at the tool boundary, before the next model decision. If an edit/write finds newly applicable instructions, release the prepared call without executing it. Its result says the path was not changed, gives the instructions (or their scoped reference), and invites the model to reconsider and retry. A retry is a fresh prepared/permission-checked call. With nothing new, execute normally with the existing revalidation. Never auto-retry a write on the model's behalf.

For example, a prepared call `42` for `web/api/x.rs` can advertise `["web/AGENTS.md", "web/api/AGENTS.md"]`. If the first scope is already delivered and the second permitted, fetch only `{"prepared_id":42,"paths":["web/api/AGENTS.md"]}`. If absent, proceed; if present and the call is a write, release `42`. No second request is needed for a tool outside scope or when every candidate is already delivered.

## 4. Delivery across machines, turns, and checkpoints

A source is identified by **machine, workspace, and workspace-relative instruction path**, bound to the supplying attachment/instance. Do not identify a checkout by Git remote, branch, or commit. Preserve scope even when rendering workspace-relative paths, across reattach to a different workspace, and when two paths look identical on different machines.

Deduplicate the **body** separately, by digest of the exact file bytes. The first delivery carries the full body and its scope. If a second machine supplies identical bytes, it still gets a delivery record and a reminder naming the new scope and the already-visible source; do not repeat the body. No reference to a body that is only in storage, a summary, or another session. Changed bytes require a full body unless those exact bytes are otherwise already present. For a held write, a *new scope* is new information even if its body is shared.

The native daemon records scoped deliveries in the replayable history, separately identifiable from root `agent_md_loaded` input. Key the delivered set to what is actually available to the model, not what the runtime has fetched. Parallel calls may share a fetch and one rendered body, but **all mutations** in that batch that depend on a not-yet-delivered scope are held; a sibling read is not evidence that the model already saw it. Resume/fork/revert reconstruct state from the visible history, not a process-global cache. Bound any negative lookup cache to its workspace and context lifetime; misses must not permanently hide new files.

At compaction, refresh the daemon user/preset, project, and workspace-root layers as full instructions, preserving the existing unavailable-workspace fallback and [frozen-context](frozen-context.md) semantics. Do not pin or eagerly re-read the visited nested files. Their old reminders may be summarized, but a summary does not mark a scope or body as delivered. Re-read when the next qualifying access enters that scope; send full text unless that exact body is again visible. Nested loads append in place: they do not rebuild the system prompt or force a root refresh.

## 5. Delivery plan and acceptance

1. **Root ownership.** Reserve `AGENTS.md` in the agent directory parser, add the daemon user/preset source, implement root-only runtime lookup including mixed versions, and update admission, checkpoints, and native attachment paths. Test no-project/no-runtime, preset replacement/fallback, ordering before project and workspace, two attachments/one user file, old-location exclusion, disabled and ACP paths, size/encoding diagnostics and frozen replay. Update the configuration, agent, runtime and security references, including the stale claim that every native follow-up re-reads root files.
2. **Native prepared-call discovery.** Add the negotiated fields/method, bounded runtime lookup, daemon permission filtering, and read/hold/retry behavior. Test local and wire paths; directory listing vs file read, nonexistent write targets, excluded legacy subtree, traversal/symlink/non-regular/invalid handle, old peers, `deny`/`ask`, no disclosure on denied calls, failures and parallel read/write or write/write batches. No eager descendant enumeration or new ACP traffic.
3. **Scoped replay and deduplication.** Land durable scope/body delivery, cross-machine references, and compaction handling with the execution feature (do not enable a partially replayable feature by default). Test identical vs changed bodies on separate machines, sibling isolation, same machine reattached elsewhere, full body after compaction, resume/revert, no stale reference, and reviewer isolation. Exercise native use of the actual tools and ACP use over the bridge, not just the lookup helper. Keep event/protocol/schema compatibility, bumps, and frozen fixtures per the contributor guide. Run focused tests and checks for the changed behavior and wire surfaces, not the full gate suite.

## Comparison

Claude Code documents [user and project startup instructions](https://code.claude.com/docs/en/memory#how-claudemd-files-load), [conditional AGENTS.md loading](https://code.claude.com/docs/en/memory#when-claude-code-reads-agentsmd), and [root CLAUDE.md refresh versus nested on-demand reload](https://code.claude.com/docs/en/context-window#what-survives-compaction). Cookie adopts the scope/lifetime distinction, not Claude's filename precedence, upward walk, or Bash triggers. Cookie explicitly guarantees the daemon user's checkpoint refresh; Anthropic's compaction table names project-root `CLAUDE.md`, not the user-level file.
