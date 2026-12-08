# Restart Recovery [restart_recovery]

Complete `config.toml` using the defaults:

```toml
[restart_recovery]
auto_resume = false
scan_window = "1d"
```

An omitted table inherits; an authored table replaces it completely, with
defaults for omitted fields. Unknown fields fail. See
[config.toml](configuration.md) for layer precedence.

| Key | Type | Default | Description |
|---|---|---|---|
| `auto_resume` | boolean | `false` | Resume the sessions a daemon restart cut off as soon as the daemon is up, each with its restart notice. Off, they wait for Resume or your next message. |
| `scan_window` | duration string | `"1d"` | How far back the startup scan looks for sessions a restart cut off, by their last activity: an integer followed by `ms`, `s`, `m`, `h`, or `d`. `"0"`, or any zero duration, turns the scan off. |

## What a restart does to a running session

A run is **ended by a restart** when the daemon crashes or is killed
mid-run (the run ends `interrupted`, "daemon restart", when the session is
next adopted), or when the daemon shuts down cleanly mid-run, on a stop
signal or `cookie daemon restart --now` (the run ends `cancelled`).

When that happens to a root session:

- It is [held](../sessions/held.md) with the reason *interrupted by a daemon
  restart*: no run starts on its own, goal reminders stop, plugins and
  runtimes are refused, a cron fire into it is skipped, and mail from
  agents other than its parent is refused. Reports from its own subagents,
  delegations, and background calls are taken and wait.
- Its agent gets a **restart notice**, once per cut-off run, that says how
  the daemon stopped and names the background calls and subagents the
  restart ended, at most ten of each with a count of the rest. For an ACP
  agent it adds that the agent's own process restarted too.
- The messages you had queued behind the run, and those you steered into
  it that it never reached, are kept.

A clean shutdown records the hold and the notice before the daemon stops; a
crash records them when the daemon next adopts the session, at startup (see
below) or when it is first opened.

A subagent whose run a restart cut off is not held and gets no notice: its
parent's notice names it, and the parent decides whether to wake it.

**Resume**, or any message you send, clears the hold and starts one run.
That run takes the notice first, then the messages that waited in the order
they arrived, then your kept queued and steered messages in the order you
sent them, then the new text. You can dismiss the notice before resuming;
the other messages go with the next run. A failure of that run counts toward
`[model_retry] standard_retries` together with the failures before the
restart; the run the restart ended counts for nothing.

## The startup scan

Once the daemon is ready, it scans for the sessions the last restart cut
off, as a status task clients show (*Checking sessions a restart cut off*):

1. It reads the activity journals of the months the window reaches back
   to, and no session's log.
2. It adopts each root whose latest journal entry says running and whose
   last activity falls inside `scan_window`, which records its hold and
   notice. No other session's log is opened.
3. With `auto_resume = true`, it resumes every session it held this way,
   and every one a clean shutdown held inside the window, all at once.

The scan runs once per start and reads `[restart_recovery]` then; a change
applied while the daemon runs takes effect at the next start.

Sessions outside the window are left alone at startup. The session list
shows such a root as interrupted from its journal entry, without opening
it, and the daemon holds it when it is first opened, whatever
`auto_resume` says: a stale session is never resumed on its own.
