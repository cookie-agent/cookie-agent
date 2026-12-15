# Held sessions

A session can start runs on its own: a subagent reports, another agent sends
mail, a plugin or a cron job delivers a prompt, or a goal reminds the agent
to go on. When that goes wrong, the session is **held** instead of trying
again and again.

## When a session is held

- **You stop its run while something could start the next one**: a
  message waiting for it, an active goal, or a background call, subagent,
  or plugin that will report. Stop (Esc in the TUI, the Stop button on the
  web) ends the run, and none of these starts the next one. With nothing
  such, a stop holds nothing.
- **You revert it** to a point where messages were still waiting: they
  wait for you.
- **Its runs keep failing.** A run that fails is tried again after a short
  backoff, as long as the failures in a row stay within
  [`[model_retry]`](../engine/models.md#model_retry) `standard_retries`
  (a negative value never holds). Past that, the session is held, and a
  push notification says so.
- **A daemon restart cut off its run**, by a crash or by a clean shutdown
  (`cookie daemon restart`, or stopping the daemon). See below.

### After a daemon restart

A root session is held after a restart when the daemon crashed or was
killed mid-run (the run ends `interrupted`, "daemon restart"), when it shut
down cleanly mid-run (the run ends `cancelled`), or when its turn had
finished but it was waiting on a background call or a subagent, including a
child waiting on its own work; the outcome of that last turn does not
change. A future cron fire, a goal, or a plugin or runtime that may still
send does not hold it on its own.

The session is held so that nothing restarts on its own while background
calls and subagents the restart killed may have left things half done. Its
agent gets a **restart notice**, once per interrupted turn or wait, that
says how the daemon stopped and names the background calls and subagents
the restart ended, at most ten of each with a count of the rest; for an ACP
agent it adds that the agent's own process restarted too. The messages you
had queued behind the run, and those you steered into it that it never
reached, are kept.

A clean shutdown records the hold and the notice before the daemon stops; a
crash records them when the session is next opened, or at startup when the
daemon scans for such sessions. A subagent the restart cut off is
interrupted but not held, and gets no notice of its own: its parent's
notice names it, and the parent decides whether to wake it.
[`[restart_recovery]`](../engine/sessions.md#restart_recovery) sets how far
back the startup scan looks, and whether such sessions resume on their own.

## While it is held

- Nothing starts a run of the session on its own, and goal reminders stop.
- What was waiting stays waiting: nothing is lost.
- Reports from its own subagents, delegations, and background calls are
  taken and wait too.
- Plugins and runtimes are refused with `producer_rejected`, a cron job's
  fire into it is skipped (`session held`), and mail from any agent other
  than its parent is refused.

The transcript records why (*Automatic runs held: stopped by you*,
*failed 4 times in a row: ...*, or *interrupted by a daemon restart*), and
the banner above the composer says it too: *Interrupted by a daemon
restart* for a restart.

What waits is listed above the composer, in the order the next run sends
it; only the restart notice can be dismissed. In the session list a held
session sorts with the active ones and shows a pause mark, or an
*interrupted* mark after a restart. See the
[TUI](../clients/tui.md#steering-queueing-and-the-pending-strip) and the
[web client](../clients/web.md#sessions-and-chat).

## Resuming

- **Resume** clears the hold and sends what waits in one run. On the web it
  takes the place of Send and Queue, and sends the composer's text too, if
  any. In the TUI, click *resume* on the banner above the composer, or press
  Enter in an empty composer.
- **Any message you send** resumes the session as well, and takes what waits
  with it.
- **A subagent's parent** resumes it by sending it a message.

After a restart, that run takes the restart notice first, then the
messages that waited in the order they arrived, then the messages you had
queued or steered that the cut-off run never reached, then your new text.
The notice alone can be dismissed before you resume; everything else goes
with the next run. A failure of that run counts toward `[model_retry]
standard_retries` together with the failures before the restart; the run
the restart ended counts for nothing.

See [Held sessions](../reference/protocol.md#held-sessions) in the protocol
reference.
