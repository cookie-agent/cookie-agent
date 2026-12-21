# Automation

How the daemon fires cron jobs and accepts webhooks. The jobs and webhooks
themselves live in the data directory (`crons.json`, `webhooks.json`), not in the
configuration. How tables inherit and when a change applies is on
[config.toml](configuration.md).

## Cron jobs [cron] {#cron}

Control how the daemon fires cron jobs, the prompts you and agents schedule
into sessions (see [Scheduling prompts](../sessions/scheduling.md)).
Complete `config.toml`:

```toml
[cron]
enabled = true
max_consecutive_failures = 3
history = 20
missed_grace = "10m"
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Whether the daemon fires jobs. With `false`, each due fire is recorded as skipped (`firing turned off`) and the job moves to its next fire; jobs, the `cron.*` requests, and the cron tools keep working. |
| `max_consecutive_failures` | integer | `3` | Failures in a row that disable a job, unless the job sets its own `max_consecutive_failures`. A failure is a fire that cannot start or a run it started that ends `failed`; skips and cancelled runs do not count, and a completed run resets the count. Must be at least 1. |
| `history` | integer | `20` | Recent fires kept per job, plus any older fires still pending or awaiting a run's end. Must be 1..=1000. |
| `missed_grace` | duration | `"10m"` | How late a fire missed while the daemon was down still runs. When the daemon starts, a job's latest missed fire no older than this fires once; the fires before it are recorded as skipped (`daemon was down`). A whole number with `ms`, `s`, `m`, `h`, or `d`; `"0s"` catches nothing up. |

## Webhooks [webhooks] {#webhooks}

Limits for incoming webhooks, the URLs that turn HTTP requests into
messages in sessions (see [Webhooks](../sessions/webhooks.md)). The address
webhook URLs are built on, and the port that serves them to the internet,
are [`[public]`](server.md#public) settings. Complete `config.toml`:

```toml
[webhooks]
enabled = true
max_body_bytes = 1048576
inline_body_bytes = 16384
max_per_hour = 60
max_consecutive_failures = 3
backlog = 100
history = 50
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Whether the daemon accepts webhook requests. Off, every webhook URL answers `404`; webhooks are kept and work again once it is on. |
| `max_body_bytes` | integer | `1048576` | The largest request body accepted, in bytes; a larger request answers `413`. Must be 1..=67108864. |
| `inline_body_bytes` | integer | `16384` | The most of a body the event's message shows inline, in bytes. A larger body is stored as an artifact the agent can read, and only its start is shown. Must be 1..=1048576. |
| `max_per_hour` | integer | `60` | Events a webhook accepts per rolling hour, unless it sets its own; more answer `429`. 0 or less means no limit. |
| `max_consecutive_failures` | integer | `3` | Failures in a row that disable a webhook, unless it sets its own. 0 or less never disables. |
| `backlog` | integer | `100` | Events a new-session webhook holds while as many of its sessions run as it allows; a full backlog answers `503`. Must be 1..=10000. |
| `history` | integer | `50` | Recent deliveries and failures kept per webhook, plus events still waiting for delivery or a run's end. Must be 1..=1000. |
