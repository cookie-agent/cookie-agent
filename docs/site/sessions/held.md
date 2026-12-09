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
  backoff (1 s, 2 s, 4 s, ... up to `[model_retry] backoff_ceiling_ms`),
  as long as the failures in a row stay within `[model_retry]
  standard_retries` (3 by default; negative never holds). Past that, the
  session is held, and a push notification says so.
- **A daemon restart cut off its run**, by a crash or by a clean shutdown
  (`cookie daemon restart`, or stopping the daemon). The session is held so
  that nothing restarts on its own while background calls and subagents the
  restart killed may have left things half done, and the agent is told what
  ended with a restart notice. A crash records the hold when the session is
  next opened, or at startup when the daemon scans for such sessions; a
  clean shutdown records it before the daemon stops. A subagent the restart
  cut off is not held: its parent's notice names it, and the parent decides
  whether to wake it. See [Restart recovery](../engine/restart_recovery.md).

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

**The queue box**, the strip above the composer, lists everything that
waits, in the order the next run sends it: the restart notice, reports,
background results, mail, cron, webhook, plugin and runtime messages, goal
reminders, and your own queued messages. Each row says who sent it. Your
own messages go back into the composer on a click, as while a run goes; any
other row opens its whole text. Only the restart notice can be dismissed. The
box shows three rows and folds the rest into *+N more*, which expands the
list on the web and opens a picker in the TUI. The box is there whatever
the session's state: while a run goes it lists what the run takes at its
next step and what waits for its end, and on an idle session it lists what
is about to start a run, with when a retry's backoff lets it start.

In the session list a held session sorts with the active ones and shows a
pause: before its title on the web (red when its runs kept failing, its
tooltip saying why), and `⏸` after its title in the TUI. A session a
restart interrupted shows an amber *interrupted* mark instead: a power-off
icon on the web, `↻` after its title in the TUI. It shows so even before
the daemon has looked at the session, when the list only knows it was
running when the daemon stopped.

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
The notice alone can be dismissed before you resume (`session.queue.dismiss`);
everything else goes with the next run.

Clients use `session.held.resume` (client protocol 1.34.0),
`session.queue.dismiss` (client protocol 3.0.0), and `SessionMeta.queue`
with `session.queue.read` (client protocol 3.1.0); see
[Held sessions](../reference/protocol.md#held-sessions) in the protocol
reference.
