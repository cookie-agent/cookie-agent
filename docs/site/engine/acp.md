# ACP Agents [acp]

Control how the daemon runs ACP agents, the external coding agents such as
Claude Code, Codex, and Antigravity CLI that runtimes host and that take a
session's turns over the Agent Client Protocol (see the
[ACP agents guide](../extend/acp-agents.md)). The agents themselves are
declared on their runtime, under
[`[runtimes.<id>.acp.agents.<agent>]`](../runtimes/tools.md#acp-agents), or
once for every runtime under `[acp.agents.<agent>]`. Complete `config.toml`:

```toml
[acp]
idle_shutdown_ms = 300000

[acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code"
tool_search = "agent"
```

An omitted table inherits; an authored table replaces the lower table and
uses defaults for omitted fields. Unknown fields fail; see
[config.toml](configuration.md).

| Key | Type | Default | Description |
|---|---|---|---|
| `idle_shutdown_ms` | integer | `300000` | How long an agent's process stays up with no turn in progress before the daemon stops it. Each agent runs one process per runtime, shared by its sessions; the next turn starts it again and resumes the session's ACP session. Must be at least 1. |
| `steering` | table | none | Override when cookie sends a steer to a running adapter. Keys are exact adapter names from `initialize` (`info.name` in v2, `agentInfo.name` in v1), not the declared agent IDs. Values are `adapter` or `after_tools`. An omitted name uses the [built-in policy](#steering-while-tools-run). |
| `agents.<agent>` | table | none | An ACP agent every runtime offers (all but `global`), run on each runtime's own machine. Its fields are those of a runtime's declaration: `command`, `env`, `description`, `enabled`, `cache_ttl`, `tool_search`. A runtime's own `[runtimes.<id>.acp.agents.<agent>]` of the same key replaces it on that runtime, with another command or `enabled = false` to leave it off there. |

The next idle period reads `idle_shutdown_ms`; the next run reads the
steering policy. Neither change needs a daemon restart.

## Steering while tools run

- **`adapter`**: Send the steer through ACP without a client-side tool wait.
  The adapter decides when to take it. This does not ask the adapter to
  interrupt a tool, and is the default where no exception is listed below.
- **`after_tools`**: Keep the steer in cookie's pending queue until the
  adapter's reported foreground tools finish and cookie's MCP bridge hands
  off outstanding replies. This is a fallback for adapters that would
  otherwise interrupt a tool. It does not wait on background work or delay
  Stop, and cannot guarantee insertion before the adapter's next model request.

Set an explicit override if your adapter needs different behavior:

```toml
[acp.steering]
"example-acp" = "after_tools"
"@agentclientprotocol/claude-agent-acp" = "adapter"
```

These are the adapters opted into `after_tools` by default:

| Adapter name | Upstream tracking |
|---|---|
| `@agentclientprotocol/claude-agent-acp` | [Choose steering priority (#1350)](https://github.com/agentclientprotocol/claude-agent-acp/pull/1350), [steering extension on native v2 (#1682)](https://github.com/agentclientprotocol/claude-agent-acp/pull/1682). A regular busy v2 prompt can interrupt a foreground call before it replies. |
| `@zed-industries/claude-code-acp` | Former name of the same adapter; see the [next-boundary proposal (#1175)](https://github.com/agentclientprotocol/claude-agent-acp/pull/1175), closed as a duplicate of [#1350](https://github.com/agentclientprotocol/claude-agent-acp/pull/1350). |
| `gemini-cli` | [Safe mid-turn steering in ACP (#30048)](https://github.com/google-gemini/gemini-cli/issues/30048). A second prompt aborts the previous prompt and its in-flight tools. Cookie waits for tools, but Gemini may still cancel the previous prompt and start a new one. |

Cookie does not send experimental priority fields. It leaves native delivery
alone on [Codex ACP](https://github.com/agentclientprotocol/codex-acp/blob/main/docs/steering.md),
[Antigravity CLI](https://github.com/manaflow-ai/cmux/pull/74251), and
[OpenCode](https://github.com/anomalyco/opencode/pull/54394). Antigravity CLI
is separate from `gemini-cli`.
The [ACP prompt delivery proposal (#1261)](https://github.com/agentclientprotocol/agent-client-protocol/pull/1261)
is separate from a guarantee about foreground tools: it lets a client ask to
steer or queue, but leaves the safe insertion point to the adapter.

Cookie keeps ACP v2 for Claude when the adapter offers it. Claude's older v1
`_session/steering` extension can also interrupt a running tool; regular v1
prompts queue behind the current turn instead of giving a reliable
between-tools steer. Neither replaces the guard while
[selectable steering priority (#1350)](https://github.com/agentclientprotocol/claude-agent-acp/pull/1350)
is unavailable.
