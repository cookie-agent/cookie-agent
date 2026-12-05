# Silent replies

Status: **implemented** (2026-12-05; client protocol 1.118.0, plugin 1.55.0), with the user's decisions of 2026-12-05 in
[section 11](#11-decisions). Client protocol minor bump (one optional
field); no history converter; no `config.toml` change.

## 1. Problem

Every turn ends in an assistant message, whatever started it: the user, a
background call's result, a subagent's report, another agent's mail, a cron
job, a webhook, or an ACP agent starting work on its own. Many turns have
nothing to say: "The build is still running", "Noted, waiting for the other
two". Each one:

- shows as a reply in the transcript, a row the user scrolls past even in
  the reduced mode, since a reply never folds
  ([reduced transcript](reduced-transcript.md) section 2);
- sends a push and marks the root unread ([unread
  sessions](unread-sessions.md) section 2);
- in a subagent, reports to its parent
  ([background tools](background-tools.md) section 7.2), which wakes the
  parent, whose own turn then has nothing to say either, and so on up.

## 2. Goals and non-goals

Goals:

- an agent can end a turn with **nothing for the user**, with one tag;
- such a turn shows as a **folded `No reply` row**, inside the `Worked for`
  row in the reduced mode, that opens to what the agent actually wrote;
- it **notifies no one**: no push, no unread mark, no subagent report;
- **agents are told** of the tag (section 7).

Non-goals:

- hiding the turn: it stays in the history, the model's next request, and
  the transcript, one click away;
- the engine deciding on its own that a reply is empty: only the agent's
  tag makes a turn silent;
- limiting the tag to some turns: it works in any turn, the user's own
  included (decision 3);
- cache-aware idle compaction's quiet runs (`is_quiet`), which are another
  thing and stay as they are.

## 3. The tag

```text
<no_reply/>

<no_reply>Build 14 still running; checking again when it reports.</no_reply>

Build 14 is still running; I'll check again when it reports.
<no_reply/>
```

A message is **silent** in one of two forms (decision 2):

- **the whole message** is one element, with leading and trailing white
  space trimmed: `<no_reply/>` (also `<no_reply />`), or `<no_reply>` …
  `</no_reply>` around a **note**, any Markdown without `</no_reply>`;
- **the message ends with a `<no_reply/>` line**: its last nonblank line,
  trimmed, is `<no_reply/>` (or `<no_reply />`); the text before it is the
  note.

The note shows only when the row is opened; with neither form, nothing.

- **The message** is the text of the turn's model response, all its text
  parts joined, as `final_text` is joined today
  (`runtime/model_loop.rs`). For an ACP agent, the text of its round.
- **Anything else is a reply**, the tag showing as text: a tag elsewhere in
  the message, inside code, or with attributes. A message with an
  `<attach …/>` tag is a reply, since the user should see the attachment.
- **Lower case only, no attributes.**
- **Text between tool calls** that is silent (a model writing
  `<no_reply/>` before a call) is **filler**: it folds into the work like
  `…` does and never breaks it ([reduced transcript](reduced-transcript.md)
  section 2).
- **One parser** in the protocol crate, beside `message_attachment.rs`:
  `cookie_agent_protocol::no_reply::parse(text) -> Option<NoReply<'_>>`,
  with `NoReply { note: Option<&str> }`. The engine and both clients call
  it, so they always agree.

## 4. What the engine does

- **The run's outcome** says so: `RunOutcome::Completed` gains
  `silent: bool` (`#[serde(default, skip_serializing_if = "is_false")]`).
  `final_text` stays the text as written, so `get_subagent_result` keeps
  the note.
- **The model's history keeps the message as written.** The next request
  carries `<no_reply/>` as the agent's last message.
- **No push and no unread mark.** `push_signals` arms nothing for a
  silent `Completed` run; an earlier armed settle that has not been sent
  stays armed. Unread follows the push, so the root is not marked unread.
- **No subagent report**, ever, for a silent turn of a delegated session
  (decision 4): no producer message, so the parent is not woken. A parent
  learns that a quiet child is done from `waiting_on` dropping `subagent`,
  as it does today. Calls that wait for the child's turn are not reports
  and still get it: a foreground `delegate_subagent` and
  `get_subagent_result` return the text as written, marked `silent`.
- **`cookie run`** prints nothing to stdout for a silent run and exits 0;
  `--json` carries `"silent": true` beside `final_text`.
- **Goals, crons, webhooks, and messaging** are otherwise unchanged: a
  silent turn is a completed turn.

## 5. Transcript: full mode

A silent message renders as one folded row in place of its text, like a
thinking row, with the note's first line beside the label (decision 6):

```
🤫 ▸ No reply · Build 14 still running; checking again when it reports.
```

- the note's first line is muted and cut with `…` to the width; with no
  note, the label alone;
- clicking opens it: the note renders as Markdown below the row, muted.
  Open state is view state, like a thinking row's;
- **while it streams**, a text part whose text so far is a prefix of
  `<no_reply` is held back (at most nine characters), and one that starts
  with `<no_reply` shows as a live `No reply` row. The trailing form cannot
  be known before the message ends: its text streams as a reply and folds
  when it ends. When the part ends, `no_reply::parse` decides, and a part
  that turned out not silent shows as text.

## 6. Transcript: reduced mode

- **A silent reply is work.** `reply_start` puts the silent message among
  the work, so a silent block has no reply and is its work row alone:

  ```
  ▸ Worked for 1m 23s · 7 tool calls · no reply
  ```

  Opening the row shows the work as full mode does, ending with the
  `No reply` row of section 5, which opens to the note.
- **A silent block with no other work** (the agent replied at once) still
  folds: `▸ No reply · <the note's first line>`.
- **A live row** says nothing new for a silent text part: its text line
  keeps the last thinking line, as for filler.
- **Quiet wake-ups fold together** (decision 5): a silent run and the
  producer messages that woke it (background results, subagent reports,
  agent mail, cron and webhook messages, an ACP agent's own start; never a
  user message) fold into one row, and consecutive such runs share it:

  ```
  ▸ 3 quiet wake-ups · 2m 4s · 5 tool calls
  ```

  Opening it shows each wake message and each run's row as they stand
  today. A user message, a run that is not silent, a warning, or a
  compaction ends the stretch. `FoldPlan` works it out beside the
  one-run-one-row folds.

Folded media ([folded media](folded-media.md)) under a silent row show as
under any work row.

## 7. Telling agents

Through the system prompt, the same way agents learn the `<attach/>` tag: a
new prompt block, `no_reply`, after the attachments block, the same text
for every turn and every agent (decision 3: it neither limits nor
discourages the tag):

> To end a turn with nothing for the user, make your whole final message
> `<no_reply/>`, or `<no_reply>a short note</no_reply>`; a message whose
> last line is `<no_reply/>` counts too, the text before it becoming the
> note. The user is not notified, and the turn shows folded, with the
> note's first line. A parent agent is not told either.

**How each kind of session gets it:**

- **New native sessions** have it in the system prompt from their first
  request, like the other blocks: composed at run admission, frozen into
  `run_started`, and shown in the system prompt row.
- **Native sessions that already exist** get it without losing their
  prompt cache: the system prompt is frozen between refresh points
  ([frozen context](frozen-context.md) section 6.2), so the block is added
  to `live_prompt_blocks`, and the next run's
  `prompt_blocks_announced` announces it in place as a new block (a user
  turn after the cached prefix, as a changed `skills` block is announced
  today). At the session's next refresh point (a compaction, an agent
  change) it moves into the system prompt.
- **ACP agents** get it in the context cookie sends when it opens their
  session, after the attachments text: appended to their system prompt for
  agents that take one (Claude Code, Codex), which cookie sends again on
  every resume and fork, and in the first prompt for others.
- **ACP sessions that are already live** keep their context for the life
  of the ACP session, so the next prompt carries the block once, as a
  `<no_reply_available>` note, as a machine change is sent with
  `<machines_changed>` today; the session records that it was told.

The tag needs no tool and no tool description: the prompt block is the
only place it is taught.

## 8. Protocol and compatibility

- **Client protocol:** minor bump; `RunOutcome::Completed.silent`. Older
  clients ignore it and show the tag as text, as they showed `<attach/>`.
  Plugin protocol: minor bump only if its schema carries `RunOutcome` (to
  check at implementation).
- **History:** the new field defaults to false; old sessions whose text
  happens to be silent render folded in new clients, since the clients
  parse the text, but they notified when they ran.
- **Configuration:** none.

## 9. Docs

- `docs/site/reference/system-prompt.md`: the `no_reply` block;
- `docs/site/extend/acp-agents.md`: what the first prompt carries gains
  it;
- `docs/site/sessions/delegation.md`, `scheduling.md`, and `webhooks.md`:
  silent turns, and that a silent subagent turn reports nothing;
- `docs/site/clients/web.md` and `docs/site/tui/transcript.md`: the
  `No reply` row and quiet wake-ups;
- the background tools spec's section 7.2 gains a pointer to section 4.

## 10. Phases

1. Protocol and engine: the parser, `silent` on the outcome, pushes and
   unread, subagent reports, `cookie run`, the prompt block for native
   sessions (new and announced) and ACP agents (opened and live).
2. Client state and both clients: the `No reply` row, silent replies as
   work, filler, streaming hold-back.
3. Quiet wake-ups folding together.

## 11. Decisions

The user decided on 2026-12-05:

1. **The tag is `<no_reply/>`**, not `<silent/>`, and the row is
   labelled `No reply` to match.
2. **A message that ends with a `<no_reply/>` line is silent too,** the
   text before it the note.
3. **The tag works in every turn,** the user's own included, and the
   prompt neither limits nor discourages it.
4. **A silent turn never reports to the parent,** not even a child's last
   one; the parent sees `waiting_on` change.
5. **Quiet wake-ups fold together** with the messages that woke them.
6. **The `No reply` row shows the note's first line** beside the label.

## 12. Implementation notes (2026-12-05)

- **Where it lives.** `cookie_agent_protocol::no_reply` parses the tag
  (`parse`, and `may_be_silent` for a streaming part);
  `RunOutcome::completed` sets `silent` as the run ends. The engine's
  block is `prompt_blocks::NO_REPLY_PROMPT`; the live ACP note is
  `acp_no_reply_note` in `acp/runner.rs`. Clients share
  `transcript_mode::{silent, silent_reply, no_reply_note}`, and the fold
  plan's quiet stretches (`quiet_runs`, `wake_row`).
- **Deviations.**
  - The prompt's last sentence reads "If you are a subagent, your parent
    is not told either", so a root agent is not told of a parent it does
    not have (section 7).
  - A foreground `delegate_subagent` and `get_subagent_result` return the
    text as written, whose tag shows it was silent; nothing else marks it
    (section 4).
  - A silent run arms no push; an earlier armed one is already disarmed
    when the next run starts, as before (section 4).
  - The note shows as plain text, muted and wrapped, as a thinking row's
    text, not as Markdown (section 5).
  - A streaming text that is a prefix of `<no_reply` shows as a live
    `No reply` row rather than being held back; empty text shows as
    nothing yet (section 5).
  - In the reduced mode a silent reply with no other work and no message
    that woke it shows as the full mode's row, icon included (section 6).
  - A quiet wake-up row's time is the sum of its blocks' own times, not
    the span from the first to the last; a stretch folds as quiet wake-ups
    only when it holds a message that woke one of its runs, so a silent
    answer to the user's own message reads `Worked for … · no reply`
    (section 6).
  - The `<instructions_changed>` announcement's closing sentence, which
    names each block, is unchanged, so announcements already in a
    session's history render as before (section 7).
  - No tests were added (the user's standing preference); existing tests
    were updated for the new field.

