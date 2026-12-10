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

## Which sessions a restart holds

A root run is **ended by a restart** when the daemon crashes or is killed
mid-run (the run ends `interrupted`, "daemon restart", when the session is
next adopted), or when the daemon shuts down cleanly mid-run, on a stop
signal or `cookie daemon restart --now` (the run ends `cancelled`).

A root is also affected if its turn already finished but it was waiting on a
background call or a subagent, including a child waiting on its own work.
The outcome of its last turn does not change. A future cron fire, goal, or external
registration alone does not trigger restart recovery.

In either case, only the root is held:

- It is [held](../sessions/held.md) with the reason *interrupted by a daemon
  restart*: no run starts on its own, goal reminders stop, plugins and
  runtimes are refused, a cron fire into it is skipped, and mail from
  agents other than its parent is refused. Reports from its own subagents,
  delegations, and background calls are taken and wait.
- Its agent gets a **restart notice**, once per interrupted turn or wait, that says how
  the daemon stopped and names the background calls and subagents the
  restart ended, at most ten of each with a count of the rest. For an ACP
  agent it adds that the agent's own process restarted too.
- The messages you had queued behind the run, and those you steered into
  it that it never reached, are kept.

A clean shutdown records the hold and the notice before the daemon stops; a
crash records them when the daemon next adopts the session, at startup (see
below) or when it is first opened.

A subagent whose run was cut off is interrupted, on both a clean shutdown
and a crash. It gets neither a restart hold nor a continuation prompt.
Its parent decides whether to contact it again.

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
