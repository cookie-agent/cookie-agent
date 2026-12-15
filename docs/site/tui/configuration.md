# tui.toml

The terminal client reads `~/.cookie-agent/tui.toml`, apart from the
engine's `config.toml`, and no other file. Every setting is an optional
top-level key, not a table. This is a complete file:

```toml
minimum_event_level = "warning"
theme = "auto"
transcript = "reduced"
```

A missing file or key uses the default. Unknown keys, wrong types, and
malformed values fail with the path and the offending key.

| Key | Purpose |
|---|---|
| [`minimum_event_level`](#minimum_event_level) | Filter diagnostic rows |
| [`theme`](#theme) | Select the terminal palette |
| [`transcript`](#transcript) | Fold agent work into one row per reply, or show all of it |

See [Terminal UI](../clients/tui.md) for using the TUI.

## minimum_event_level

Which diagnostic rows appear in the conversation: `"debug"`, `"info"`,
`"warning"` (the default), or `"error"`, from least to most severe.

Rows below the threshold stay in the session. `/events` in the command
palette changes the filter for the running TUI only, without editing the
file. While the filter is not the default, the conversation's header shows
it on the right (`events ≥ debug`); click it to cycle the levels.

## theme

The terminal palette:

| Value | Selection |
|---|---|
| `"auto"` | Detect the terminal background, ignoring `COOKIE_THEME` |
| `"default"` | Light palette |
| `"dark"` | Dark palette |

Any value in the file takes precedence over `COOKIE_THEME`, including
`"auto"`. When the key is omitted, `COOKIE_THEME` can select a palette; if
that variable is also unset or `auto`, the TUI detects the background with
OSC 11, then the last `COLORFGBG` field, and finally uses the light default.
`NO_COLOR` and `TERM=dumb` turn colour off after selection: the palette then
shows state by bold, italic, underline, and reverse video only.

Colour depth is detected separately. `COLORTERM=truecolor` (or `24bit`)
selects 24-bit colour; when `COLORTERM` is unset, Windows Terminal
(`WT_SESSION`, also visible inside WSL) and `TERM_PROGRAM` values `vscode`,
`iTerm.app`, `WezTerm` and `ghostty` count as 24-bit too. Otherwise a `TERM`
containing `256color` selects 256 colours, and anything else 16. Set
`COLORTERM=truecolor` to opt a capable terminal in, for example over SSH,
where these variables are not forwarded.

## transcript

How the conversation shows an agent's work: `"reduced"` (the default) folds
each reply's thinking and tool calls into one row above the reply, and
`"full"` shows every thinking block and tool call. See
[Transcript details](../clients/tui.md#transcript-details).

`/transcript reduced`, `/transcript full`, and Ctrl-O change the mode in the
running TUI and save it here. This is the one key the TUI writes: it
rewrites only this key, keeping the file's comments and other keys, and
creates the file when it is missing. A file that no longer parses is left as
it is, and the bottom bar says the mode was not saved; the new mode still
applies until the TUI exits. Other running TUIs keep their mode until they
start again.
