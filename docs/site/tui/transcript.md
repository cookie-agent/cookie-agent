# Transcript [transcript]

Choose how the conversation shows an agent's work. Complete `tui.toml`:

```toml
transcript = "reduced"
```

Accepted strings are `"reduced"` and `"full"`. The default is `"reduced"`.
Other strings and non-string values are errors. This is a top-level scalar,
not a `[transcript]` table.

- **`reduced`** folds each reply's thinking and tool calls into one row
  above the reply. While the agent works, the row
  reads `▸ Working… 42s · 3 tool calls`, with two lines under it: the latest
  line of its thinking (its step where it has one), and `⎿` and
  its latest tool call. A line it is still writing shows once it ends or
  fills the row, and a new line draws dim for a moment as it settles in.
  Any text the agent writes between calls shows in full: the row before it
  is done and reads `Worked for`, and the work after it folds into a row of
  its own. Text of only ellipses (`…`), as Kimi models write between calls,
  folds into the work. Once that work ends, it reads `▸ Worked for 1m 23s · 7 tool
  calls`, with `· 1 failed` when calls failed, or `Stopped after …` when the
  run was cancelled or interrupted. Click the row to
  open the work as the full mode shows it. A call waiting for your approval
  shows outside the fold until you answer it. A reply with no thinking or tool
  calls has no row. A run longer than the history a session opens with folds
  what is not loaded yet into its row too (`▸ Worked for 2h 5m · 40+ tool
  calls`), so the transcript reads older history as you scroll up instead
  of the run's middle, from a row of earlier messages above the run while
  its row is closed; opening the row shows the row of history not loaded,
  which reads it once it is in view. A page of history here is as many
  rows as the full mode shows for one read, a folded row counting one: the
  page reads on, up to eight reads, until the folded transcript shows that
  many new rows, and the session opens the same way. When something in the background interrupts a run, such
  as a background command of the agent's ending, the run's work stays one
  row, and the interruption folds into it.
  A [silent reply](../specs/silent-replies.md), an agent's `<no_reply/>`,
  is a `🤫 ▸ No reply` row with its note's first line, which a click opens
  to the note (in both modes); in this mode it folds into the work
  (`· no reply`), and silent runs with the messages that woke them, such as
  background results, fold into one row (`▸ 3 quiet wake-ups · 2m 4s`);
  another agent's message or a subagent's report never folds and splits
  the row.
- **`full`** shows every thinking block and tool call.

`/transcript reduced`, `/transcript full`, and Ctrl-O change the mode in the
running TUI and save it here: the TUI rewrites only this key, keeping the
file's comments and other keys as written, and creates the file when it is
missing. A file that no longer parses is left as it is, and the bottom bar
says the mode was not saved; the new mode still applies until the TUI exits.
Other running TUIs keep their mode until they start again. See
[tui.toml](configuration.md) for loading behavior.
