# Sessions [sessions]

Complete `config.toml` using the defaults:

```toml
[sessions.archive]
auto = true
root_idle_hours = 168
subagent_idle_hours = 24
subagents_newer_sessions = 10
```

An omitted table inherits; an authored `[sessions]` table replaces it
completely, with defaults for omitted fields. Unknown fields fail. See
[config.toml](configuration.md) for layer precedence.

## Archiving [sessions.archive]

Archiving packs a finished session, or a finished subagent with everything it
delegated, into one compressed file, losslessly, so loading, recovery and the
tree's index stop paying for it ([very large sessions](../specs/large-sessions.md)
section 3). An archived session shows an Archived page with its final result
and an **Unarchive** button; `send_message` to an archived subagent
unarchives it.

| Key | Type | Default | Description |
|---|---|---|---|
| `auto` | boolean | `true` | `false` turns automatic archiving off; the Archive action still works. |
| `root_idle_hours` | integer | `168` | Hours a root session's whole tree is idle, with nothing pending, before the tree is archived. |
| `subagent_idle_hours` | integer | `24` | Hours a superseded subagent's subtree is idle, with nothing pending, before it is archived. |
| `subagents_newer_sessions` | integer | `10` | How many subagents its parent delegated after one that supersede it. |

A value of 0 or less is no limit: `root_idle_hours` or
`subagent_idle_hours` at 0 or less archives a session at the first check that
finds nothing pending in it, and `subagents_newer_sessions` at 0 or less drops
the "superseded" condition.

Never archived automatically: a pinned session, a session an enabled cron job
or webhook targets, a session open in a client, and a session whose tree has
anything running, waiting for approval or input, queued, or background work.
A session unarchived for any reason waits its full idle time again, counted
from its unarchiving or its latest activity, whichever is later.

The daemon checks once a minute, with its idle-session sweep.
