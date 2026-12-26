# Sessions and recovery

When finished sessions are archived, what happens to sessions a daemon
restart cut off, automatic titles, and how often the dashboard's usage is
saved. How tables inherit and when a change applies is on
[config.toml](configuration.md).

## Sessions [sessions] {#sessions}

Complete `config.toml` using the defaults:

```toml
[sessions.archive]
auto = true
root_idle_hours = 168
subagent_idle_hours = 24
subagents_newer_sessions = 10
```

### Archiving [sessions.archive] {#archiving}

Archiving packs a finished session, or a finished subagent with everything it
delegated, into one compressed file, losslessly, so loading, recovery and the
tree's index stop paying for it. An archived session shows an Archived page
with its final result and an **Unarchive** button; `send_message` to an
archived subagent unarchives it.

| Key | Type | Default | Description |
|---|---|---|---|
| `auto` | boolean | `true` | `false` turns automatic archiving off; the Archive action still works. |
| `root_idle_hours` | integer | `168` | Hours a root session's whole tree is idle, with nothing pending, before the tree is archived. 0 or less archives it at the first check that finds nothing pending. |
| `subagent_idle_hours` | integer | `24` | Hours a superseded subagent's subtree is idle, with nothing pending, before it is archived. 0 or less archives it at the first check that finds nothing pending. |
| `subagents_newer_sessions` | integer | `10` | How many subagents its parent delegated after one that supersede it. 0 or less drops the "superseded" condition. |

Never archived automatically: a pinned session, an unread session (once you
read it, the idle time it already had counts), a session an enabled cron job
or webhook targets, a session open in a client, and a session whose tree has
anything running, waiting for approval or input, queued, or background work.
A session unarchived for any reason waits its full idle time again, counted
from its unarchiving or its latest activity, whichever is later. The daemon
checks once a minute, with its idle-session sweep.

## Restart recovery [restart_recovery] {#restart_recovery}

What a restart does to a session, and how you resume it, is on
[Held sessions](../sessions/held.md). Complete `config.toml` using the
defaults:

```toml
[restart_recovery]
auto_resume = false
scan_window = "1d"
```

| Key | Type | Default | Description |
|---|---|---|---|
| `auto_resume` | boolean | `false` | Resume the sessions a daemon restart cut off as soon as the daemon is up, each with its restart notice. Off, they wait for Resume or your next message. |
| `scan_window` | duration string | `"1d"` | How far back the startup scan looks for sessions a restart cut off, by their last activity: an integer followed by `ms`, `s`, `m`, `h`, or `d`. `"0"`, or any zero duration, turns the scan off. |

### The startup scan

Once the daemon is ready, it scans for the sessions the last restart cut
off, as a status task clients show (*Checking sessions a restart cut off*):

1. It reads the activity journals of the months the window reaches back
   to, plus the markers for roots waiting on background calls or subagents.
2. It adopts affected roots inside `scan_window` (by last activity or the
   start of a marked wait), records each root's hold and notice, and
   interrupts unfinished child turns. Unrelated trees are not opened.
3. With `auto_resume = true`, it resumes every session it held this way,
   and every one a clean shutdown held inside the window, all at once.

The scan runs once per start and reads `[restart_recovery]` then; a change
applied while the daemon runs takes effect at the next start.

Sessions outside the window are left alone at startup. A root whose journal
still says running is listed as interrupted without opening its log. A
root that was waiting between turns keeps its recorded status. Both are
repaired and held on first open; neither is resumed automatically.

## Session title [session_title] {#session_title}

Automatic session titles, made from the first user messages. Title
workflows are on [Sessions](../sessions/index.md#titles), and the model
prompt belongs to the [internal title agent](../extend/agents.md#internal-agents).
Complete `config.toml` to keep titles manual:

```toml
[session_title]
generate_on_first_turn = false
```

| Key | Type | Default | Description |
|---|---|---|---|
| `max_chars` | integer | `80` | Maximum title length in characters. Must be greater than zero. |
| `max_input_messages` | integer | `4` | How many of the session's first user messages the title agent reads, so the title stays anchored to the session's original topic. Must be greater than zero. |
| `generate_on_first_turn` | boolean | `true` | Generate a title automatically after the first user message. When `false`, no automatic title is produced (user-set titles still work). |
| `fallback_to_input_excerpt` | boolean | `true` | When the internal title agent fails or returns an unusable title, fall back to an excerpt of the first user message instead of leaving the session untitled. |

## Usage snapshots [usage] {#usage}

Only the persistent daemon collects [dashboard usage](../sessions/usage.md).
Set how often it saves changed usage aggregates to `usage.json` in the
daemon's data folder:

```toml
[usage]
snapshot_interval = "1m"
```

| Key | Type | Default | Description |
|---|---|---|---|
| `snapshot_interval` | duration string | `"1m"` | How often changed aggregates are saved: a quoted nonnegative integer with an `ms`, `s`, `m`, `h`, or `d` suffix; `"1h"` saves hourly. `"0s"` (or `"0"`) collects in memory only: the daemon neither opens an existing snapshot nor writes one, even on shutdown, and leaves an existing one untouched. |

The persistent daemon also saves pending changes on normal shutdown. The
setting is read at daemon startup. The ephemeral daemon ignores it and
neither collects dashboard usage nor opens a snapshot.
