# Agents and memory

Limits on delegation, on mail between agents, and on what plugins and
runtimes send into sessions, and the size limits of memory. How tables
inherit and when a change applies is on [config.toml](configuration.md).

## Delegation [delegation] {#delegation}

Bound delegated work and idle residency. Complete `config.toml`:

```toml
[delegation]
max_depth = 3
max_concurrency = 4
max_resident_subagents = 20
idle_eviction_after = "1h"
```

These limits do not authorize delegation. Configure eligible targets and tool
access in [Agent permissions](../extend/agents.md#tool-availability-and-delegation).

| Key | Type | Default | Description |
|---|---|---|---|
| `max_depth` | integer | `3` | Maximum delegation depth below a root session. Must be greater than zero. |
| `max_concurrency` | integer | `4` | Maximum concurrently running root-level background delegations. Excess calls queue in order, up to `4 × max_concurrency`; a full queue refuses the call. A message `send_message` sends a queued subagent waits for its task to start, and the subagent reads both in its first turn. Foreground and nested delegations bypass this queue. A value of `0` is rejected. |
| `max_resident_subagents` | integer | `20` | How many subagents of one root session's tree stay in memory before idle ones are paged out, oldest first; `0` is accepted. It is a soft threshold, not a cap on delegation: recently active subagents may keep a tree above it, and other trees are unaffected. |
| `idle_eviction_after` | duration string | `"1h"` | Minimum time since a subagent's last run ended before it can be paged out. A nonnegative integer followed by one of `ms`, `s`, `m`, `h`, and `d`, without spaces or compound units; `"0s"` is valid. |

## Agent messaging [messaging] {#messaging}

Bound agent-to-agent mail (`send_message`) inside a delegation tree.
Complete `config.toml`:

```toml
[messaging]
enabled = true
max_hops = 0
max_body_bytes = 32768
max_pending_per_session = 32
max_inflight_per_pair = 4
```

Authority to send comes from `message` permission rules in agent
documents, not from this table. With no `message` rule, a subagent may
message any session of its tree and asks before messaging another tree,
and a root session follows its `subagent` rules (see
[Agent permissions](../extend/agents.md#permissions)). A running recipient
receives mail at its next model request; an idle or finished one wakes to
read it. How mail shows in the transcript is on
[Sessions](../sessions/index.md#messages-between-agents).

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Master switch. When `false`, `send_message` fails with the `send_message:disabled` tool error even if permission rules allow the send. |
| `max_hops` | integer | `0` | Chain-length guard for message hops, counted outside the delivered message. Mail between a parent and its direct child adds no hop, so the pair can exchange as much as it needs; subagent reports are not mail and never count. A send that would exceed the limit fails with `send_message:max_hops_exceeded`. `0` or less disables the guard. |
| `max_body_bytes` | integer | `32768` | Maximum UTF-8 size of a message body. `0` rejects every send with `send_message:invalid_body`. |
| `max_pending_per_session` | integer | `32` | Pending agent mail per recipient session. Beyond the cap, new sends fail with `send_message:inbox_full` and nothing is admitted or discarded. Only mail from agents counts; reports, background results, goal reminders, and plugin messages don't. |
| `max_inflight_per_pair` | integer | `4` | Messages one session may have sent another that the recipient has not yet consumed or discarded, to stop ping-pong storms. A full window fails the send with `send_message:inflight_full`. `0` disables the guard. |

Every limit is checked when a message is sent; none is validated at load
time beyond its type.

## External producers [producers] {#producers}

Bound what plugins and runtimes may send into sessions. Complete
`config.toml`:

```toml
[producers]
max_body_bytes = 65536
```

A plugin or a runtime sends under an `external { source, name }` owner:
the daemon derives `source` from the connection (`plugin:<name>` or
`runtime:<runtime ID>`), and the sender picks a `name` for each producer it
registers. See [plugins](../extend/plugins.md).

| Key | Type | Default | Description |
|---|---|---|---|
| `max_body_bytes` | integer | `65536` | Largest body an external producer may send, in UTF-8 bytes. A larger or empty body fails the send; the body otherwise reaches the model as sent. Must be 1..=4194304. |

The limit covers external producers only. The engine's own producers
(background results, subagent reports, goal reminders) have their own
bounds, and agent mail is bounded by [`[messaging] max_body_bytes`](#messaging).

## Memory [memory] {#memory}

Whether runs have [memory](../sessions/memory.md), the size limits of memory
documents, and those of the memory snapshot a session's model sees.
Complete `config.toml`:

```toml
[memory]
enabled = true
user_max_bytes = 16384
agent_max_bytes = 16384
machine_max_bytes = 16384
project_max_bytes = 16384
overview_max_bytes = 16384
snapshot_user_bytes = 12288
snapshot_index_bytes = 4096
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Whether runs have memory. See [Turning memory off](#turning-memory-off). |
| `user_max_bytes` | integer | `16384` | Largest `user://` category, frontmatter included, in bytes. Must be positive and at most 57344. |
| `agent_max_bytes` | integer | `16384` | Largest `agent://` file, frontmatter included, in bytes. Must be positive and at most 57344. |
| `machine_max_bytes` | integer | `16384` | Largest `machine://` memory, frontmatter included, in bytes. Must be positive and at most 57344. |
| `project_max_bytes` | integer | `16384` | Largest `project://` memory other than an overview, frontmatter included, in bytes. Must be positive and at most 57344. |
| `overview_max_bytes` | integer | `16384` | Largest project overview, `project://<project>/overview`, frontmatter included, in bytes. Must be positive and at most 57344. |
| `snapshot_user_bytes` | integer | `12288` | Room for the user categories in a snapshot, in bytes of rendered text. Categories that do not fit are listed by name only. Must be positive. |
| `snapshot_index_bytes` | integer | `4096` | Room for the index of the session's machine memories in a snapshot, in bytes of rendered text, summed over all machines. Memories that do not fit are only counted. Must be positive. |

What happens to a memory over its limit is on
[Memory](../sessions/memory.md#stamps-and-size-limits). A lowered limit
applies from the next write, and the next snapshot marks the memories over
it.

The snapshot limits are measured on the snapshot's rendered text (see
[System Prompt Composition](../reference/system-prompt.md#memory-turn)): a
category or machine memory is shown only while its whole section still fits.
The run's agent's own file is measured on its escaped description and body
against the room the two snapshot limits leave in the event; a file that
does not fit is named instead of shown. A snapshot is recorded as one
session event, bounded at 64 KiB. `agent_max_bytes`, `snapshot_user_bytes`,
and `snapshot_index_bytes` together must not exceed 57344 bytes, which
leaves 8 KiB for the snapshot's fixed text, headings, and escaping; a
configuration whose limits sum to more fails to load.

### Turning memory off

`enabled = false` takes memory from every run, whatever its agent's rules say:
no memory tools, no snapshot, and no memory section in the system prompt. It
applies from each session's next run. As when a session
[detaches `global`](../sessions/memory.md), a memory turn a session already has
stays in its history until a compaction. The notes stay on disk, and you can
still read and edit them in the clients; setting it back brings them to the next
run.
