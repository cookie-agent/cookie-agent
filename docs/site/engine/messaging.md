# Agent Messaging [messaging]

Bound agent-to-agent mail (`send_message`) inside a delegation tree. Complete
`config.toml`:

```toml
[messaging]
enabled = true
max_hops = 0
max_body_bytes = 32768
max_pending_per_session = 32
max_inflight_per_pair = 4
```

Authority to send at all comes from `message` permission rules in agent
documents, not from this table; messaging is deny-by-default even when this
feature is enabled. See [Agent Messaging](../specs/agent-messaging.md). An
omitted table inherits; an authored table replaces the lower table and uses
defaults for omitted fields. Unknown fields fail; see
[config.toml](configuration.md).

All delivery is producer-backed: running recipients receive mail at their next
safe model-request boundary, and idle or finished recipients wake through the
producer reconcile path rather than user-steering machinery.

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Master switch. When `false`, `send_message` fails with the `send_message:disabled` tool error even if permission rules allow the send. |
| `max_hops` | integer | `0` | Chain-length guard for message hops. Hop counting is internal producer metadata and never appears in the delivered envelope. Mail between a parent and its direct child adds no hop, so the pair can exchange as much as it needs; subagent reports are not mail and never count. A send that would exceed the limit fails with `send_message:max_hops_exceeded`. Values `<= 0` disable the guard. |
| `max_body_bytes` | integer | `32768` | Maximum UTF-8 size of a message body. Tighter than the 256 KiB plugin body cap because agent mail should be terse. A `0` value is accepted at parse time and rejects every send at runtime with `send_message:invalid_body`. |
| `max_pending_per_session` | integer | `32` | Pending agent mail per recipient session. Beyond the cap, new sends fail with `send_message:inbox_full` and nothing is admitted or discarded. Only `Agent`-owner producer messages count; plugin, subagent-report, background-result, and goal mail never consume the budget. |
| `max_inflight_per_pair` | integer | `4` | Per-directed-pair window of unacknowledged messages, to stop ping-pong storms. A pair message is unacknowledged while accepted, admitted, claimed, or released, and acknowledged once it is consumed or discarded. A full window fails the send with `send_message:inflight_full`. A value of `0` disables the guard. |

`max_hops` and `max_inflight_per_pair` are enforced at send time and disabled
by non-positive and zero values respectively, so operators can opt out of each
guard independently. `max_body_bytes` and `max_pending_per_session` boundaries
are enforced at send time; no value here is validated at load time beyond its
type.

In the TUI and the web client, mail from a session's parent shows in the
session's transcript as a message bubble under a label that says where it
came from: *from parent agent `explore_1a2b3c4d`*. The bubble shows what the
message says, without its `<agent_message>` tags; the hint on how to reply
that closes it, as the model reads it, folds under **How to reply**. The
task the parent delegated the session with is its first such message and
shows the same way. The user's own messages have no
label. Clicking the label (in the TUI, its `↗ open`) opens the parent's
session. An ACP agent's own subagent shows its task, and any later message
from its parent, the same way.

Every other message between agents is a block of its own, which never folds
into a worked-for row and splits it instead: *Message from subagent …*,
*from sibling agent …* (another child of the same parent), *from agent …*
(any other session of the tree), or *from another session `<uuid>`* (a
session of another tree) for one the session got, and *Message to …* for a
`send_message` call the session made, an ACP agent's through cookie's tools
included. Its header shows the message's first line, and opening it shows
the whole message, without its `<agent_message>` tags or reply hint; on
the web, its arrow opens the sender's session, or the recipient's: the one
the call named by its UUID, or by a handle of the viewed tree. A subagent's report, of a turn it finished or of
a background delegation that ended, is such a block too: *Message from
subagent `explore_1a2b3c4d`*, with how its turn ended when it did not
complete (*(failed)*), showing the report without its `<subagent_report>`
tags or the note for the model that closes it.
