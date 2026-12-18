# UX review of the web app and the TUI (2026-12)

Status: **implemented** (2026-12-13 to 2026-12-15). A review of the web app,
the TUI, and how sessions ran, on 2026-12-12, proposed 46 changes; the user
approved its appearance previews on 2026-12-13, with the decisions in
section 3, and everything approved was built by 2026-12-15.

The approved previews are kept:
[appearance previews](ux-review-2026-12/index.html) (web and TUI, each item
"Now" against "Proposed") and
[compact subagents in the sidebar](ux-review-2026-12/subagents-compact/index.html)
(the options for showing active subagents under a session's row). The "Now"
screenshots are not kept: each is replaced by its description. Machine,
project, and path names in the mockups are placeholders.

## 1. What the review found

One pattern ran through it: the clients gave no feedback until the daemon
answered, so sending, approving, creating a session, and picking a model
all looked dead while the daemon was slow. The findings, numbered as in the
previews:

- **Sending and feedback, both clients (1–8).** A sent message vanished
  until the daemon recorded it at the end of run setup; a resend after a
  dropped connection could run twice; a reload during a send lost the
  message; sends had no time limit and errors showed as a short toast;
  Approve and Reject showed nothing until answered; a model picked while a
  reply streamed snapped back; waiting states (approval, compaction, queue)
  had no label.
- **Why the daemon lagged (9–15).** One command to an evicted subagent
  could hold the engine-wide lock behind slow fsyncs, freezing every
  session; startup converted every session tree before any could work;
  subagent builds could get the daemon killed for memory; very large
  sessions dragged on everything; a finished background subagent was
  polled continuously; the approval reviewer's time was invisible; a run
  could show no sign of life for long.
- **Web, how it looks (16–22).** Every tool call a full card; the failed
  count in the link colour; three diagnostic rows opening every session;
  session rows hard to scan; literal backticks on approval cards; wasted
  and shifting space; muted text just below WCAG AA contrast.
- **Web, navigation (23–32).** Navigation tiles crowding the session list;
  a new session's row off screen; no `/` commands, and Esc cancelling a
  run; new sessions with no folder, whose first tool call failed obscurely;
  internal names and raw errors on screen; icon-only panel tabs; no "always
  allow" on approvals; an alphabetical first-run provider list in six steps;
  crowded Machines rows.
- **Web on phones (33–35).** Enter always sent; the bottom bar squeezed
  three choices into one chip; panel tabs scrolled with no hint.
- **TUI (36–44).** Several actions froze it while the daemon was slow; the
  palette could quit on Enter; the session picker needed two Enters; no key
  reference; "No session selected" while a session opened; noisy tool rows;
  a cramped 80×24 layout; a blind permission-mode toggle; no session
  sidebar or search.

## 2. The proposals

Each item in the previews pairs the page as it was with a mockup of the
proposal. Most of the feedback findings shared one fix, built once in
`client_state` and drawn by both clients: show the action at once, say what
it waits for, and show a failure where it happened
([send feedback](send-feedback.md)). The daemon-side findings became the
per-tree lock and lock-free path of
[store locks and durability](store-locks-and-durability.md),
[job scopes](job-scopes.md), [archiving large sessions](large-sessions.md),
and the [lean session log](lean-session-log.md).

## 3. Decisions (2026-12-13)

The user approved all the previews, with these changes.

Rejected, keeping what was there:

- #15 no "waiting for the agent… Ns" line.
- #17 the failed count stays in the accent colour.
- #21 the new-session screen stays centred, with no prompt suggestions.
- #23 the navigation tiles stay (no icon rail or More menu on desktop).
- #25 no ⌘K palette: the `/` popover and a second Esc instead.
- #27 model error texts unchanged.
- #29 no steer/queue hint.

Changed:

- #8 no wait durations on queued or steered messages.
- #16 keep `exit 0` in the header; drop the `exit code 0` footer.
- #19 machine badges always shown; the time moves to line 2; the state mark
  on line 1, the subagent chevron under it on line 2; a wider, resizable
  sidebar.
- #26 hint the model in the tool result (which runtimes offer the tool,
  `attach_machine` only when available, distinct texts for deferred and
  nonexistent tools); keep the folder-first "Runs on".
- #30 the suggested session rule becomes a button in the answer row
  ("Always allow … in this session"), with the form behind a pencil.
- #31 ChatGPT sign-in and an OpenAI API key are separate providers; steps
  3–5 merge into one Models step that keeps the fallback order and each
  model's effort.
- #34 the sheet grip must really drag (down closes, up opens full height);
  the phone's bottom tab bar was built, with the navigation tiles behind its
  More tab (desktop unchanged).

Later decisions on the follow-ups:

- 2026-12-14: a user message counts as received once written to the log,
  and is synced to disk in the background (the power-loss trade-off is
  accepted).
- 2026-12-15: compact subagent chips sit on the line of the session row's
  chevron, replacing the machine and folder badges there, with no total; a
  chip acts as the chevron, and a single waiting subagent expands the tree
  and opens it. A collapsed open session shows only the chips.

## 4. What was built

All approved items, on main by 2026-12-14, then the follow-ups by
2026-12-15: the ChatGPT compaction checkpoint, history format 8 (the lean
log), archiving and `list_subagents`, the compact subagent chips, restart
and send fixes, and an in-progress compaction as its own transcript row
([the compaction divider](compaction-divider.md)).
