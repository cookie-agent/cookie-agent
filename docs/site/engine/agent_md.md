# AGENTS.md Context [agent_md]

Complete `config.toml` to disable automatic repository context:

```toml
[agent_md]
enabled = false
```

An omitted table inherits; an authored table replaces the lower table and uses
defaults for omitted fields. Unknown fields fail. See
[config.toml](configuration.md).

Repository-authored context is untrusted input. Review it before running in an
unfamiliar workspace; admission is independent of tool read permissions. See
[security boundaries](../daemon/security.md#agentsmd-context-files).

Controls native root and on-demand directory `AGENTS.md` discovery documented in
[Agents](../extend/agents.md#agentsmd-context). This is the global default; an
agent document may set `agent_md: true` or `agent_md: false` to override it for
that agent, for example to keep a lean agent's context free of repository
instructions:

```markdown
---
description: Minimal-context agent
mode: primary
enabled: true
models:
  - { model: "openai/gpt-5", variant: null }
agent_md: false
---
Answer using only what the user provides.
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Load daemon user, project and workspace-root `AGENTS.md` for native root context and discover directory instructions on permitted file accesses. Ordinary follow-ups replay frozen root instructions. An agent document's `agent_md` field overrides this switch. |

In the configured daemon user directory, `agents/AGENTS.md` and
`agents/<preset>/AGENTS.md` are reserved for plain instructions. The selected
preset file replaces the shared file when present; a missing preset file
falls back to the shared file. Workspace `.cookie-agent/agents/` files are
not a source for native root context. Move the text manually if needed.

Files larger than 2 MiB (`2097152` bytes) are skipped and diagnosed rather
than truncated. Unreadable and non-UTF-8 sources are diagnosed. Context is
composed general to specific (user, project, workspace) and rendered as a
provenance-labeled user turn, not as system-prompt text.
