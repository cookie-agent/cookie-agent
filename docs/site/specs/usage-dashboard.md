# Workspace Usage: cost, tokens, and caching across sessions

Status: approved to implement (2026-12-09). Not shipped. See the
[interactive preview](usage-dashboard/preview.html) for the desktop and phone
layouts with sample data.

## 1. Scope

Add **Workspace → Usage** in the web client for the connected daemon's session
store. Start with the last seven UTC calendar days (including today); also offer
30 days, plus project and provider filters. Show cost in USD, inclusive input
and output tokens, prompt-cache hit rate, and token-reporting coverage. A trend
switches between cost, tokens, and cache rate. A sortable breakdown switches between
**By agent**, **By model**, and **By provider**. Opening a row shows its
attribution and token split; native provider detail lists the models used.
These controls all use the same selection and accounting rules.

Keep the current [session Usage](../sessions/usage.md) sheet, the TUI's
`/usage`, and `session.usage` unchanged: they describe the selected session
or session tree, with the existing complete-cost and replay rules. This spec
adds a second, daemon-wide view of activity, not a replacement. Global TUI
UI, provider invoices, subscription/credit/budget tracking, client or machine
attribution, and merging multiple daemons' stores are out of scope.

## 2. What is counted

- The unit is a completed native model request (including internal model
  calls) or a completed ACP prompt round. One ACP round can cover several
  underlying model requests. This count is not a count of user messages or
  underlying provider attempts. A request for which there is no reliable
  completion record, such as a stream interrupted before usage is observed,
  is not billed by inference. The dashboard is not a billing reconciliation.
- Record the completion's time, project (with an **Unassigned** bucket), and
  the agent that did the work, including subordinate agents. Use the project
  at the time of the work, not the session's project on the day of the query.
  Each request is counted once, not again under its parent or after a restore,
  replay, fork, or revert. This view describes work performed, not visibility
  in the current transcript. Renaming a project display label need not rewrite
  usage; moving a session does not reattribute earlier activity.
- Attribute native model usage to the resolved **provider ID + model ID**,
  not just a display label or the session's current model. For ACP, use the
  harness's agent ID. In the Provider filter and breakdown, label each
  harness as its own reporting source (for example, **codex (ACP)**),
  separate from native providers even if their IDs match. Do not infer the
  upstream provider or model from the selected model or event label. Use an
  **Unknown model** bucket for activity without an attributed model. Do not split an ACP round across upstream models
  without a usage breakdown identifying those models.
- Take only metered token usage: normalized native usage and ACP prompt usage
  when reported. An ACP context-window observation alone is not a token bill
  and must not become token throughput. A price reported without token usage
  can still count toward cost; missing prices do not invalidate token usage.

## 3. Cost and missing data

The dashboard uses the price already attributed to a completed request, not
rates looked up when the user opens the page. Native costs are estimates
(including API-equivalent estimates for subscription-backed sign-in); for ACP,
use the valid increment in the harness's reported USD when available. A rate
change or catalog update must not reprice old activity.

**D1 (approved 2026-12-09): Show the priced subtotal when any activity is
unpriced.** A complete numerical aggregate remains unavailable when any
observation lacks a price. The dashboard nevertheless sums the available
estimates or reported cost increments and labels the result **Priced subtotal**
with an unpriced count. For example, `$29.08 · 57 unpriced` means only the
priced activity contributes to `$29.08`; those 57 are not `$0`. A selection
with no priced observations displays **—**, including in per-agent,
per-model, and per-provider rows. An explicitly recorded zero price is a price.
A chart bucket with no priced observation is missing, not a zero-cost observation. Cost
sorting and percentage shares use priced amounts only, with unpriced rows
last. This does not change the current session/tree complete-cost rule.

Keep three cases distinguishable: priced, unpriced with usage reported, and
neither usage nor price reported. The last never silently becomes a free
request and is shown as missing coverage; if either of the latter two is
present, no displayed number is called a complete total. The coverage card
counts **observed completions with token usage ÷ observed completions**, not
requests we cannot know about. Cost charts and rows should indicate that
coverage is partial where applicable; no data since collection started gets
an empty state, not a set of zeroes.

Tokens are aggregated independently of pricing. **Total tokens = inclusive
input + output**; cache reads and writes are subsets of input, not added on
top. A row may show tokens and a dash for cost. Missing cache fields stay
unknown, not zero; the token split shows fresh input only where it can be
derived without guessing. For the **cache hit rate**, sum cache-read tokens
and inclusive input from only observations that reported cache reads. Divide
those sums. Carry the covered-input denominator through every grouping and day
bucket; never average percentages. No covered input means **—**; explicitly
zero cache reads with covered input means **0.0%**.

## 4. In-memory collection and snapshots

**D2 (approved 2026-12-09): Collect only in the persistent daemon.** Ephemeral
runs neither collect nor read dashboard usage. Start with new activity, at
live completion boundaries, not by consuming replayed session events. Keep
in-memory aggregates keyed by **UTC day × project × agent × model**, retaining
today and the previous 29 UTC days. Keep the token quantities, cache numerator
and covered denominator, and price amounts, sources and coverage counts. Do
not retain individual requests, prompts, tool payloads, transcripts, secrets,
or artifacts for the dashboard. Opening, replaying, forking, or reverting a
session neither adds to nor subtracts from these aggregates.

**D3 (approved 2026-12-09): Checkpoint the aggregates, not the requests.**

```toml
[usage]
snapshot_interval = "1m"
```

`1m` is the default. `1h`, for example, saves hourly; `0s` runs entirely
in memory and neither loads nor modifies an existing snapshot. The setting is
read when the persistent daemon starts. Save only dirty data. On normal
shutdown, save pending changes after active model work has stopped, unless
snapshots are disabled. A crash between successful saves can lose the
unsaved work; coverage is not reconstructed from transcripts.

Use one versioned `usage.json` under the daemon's data root, holding the
retained daily bins and collection/checkpoint timestamps. Load at most this
one snapshot at startup and prune expired bins. Write a temporary sibling and
atomically replace the previous snapshot after a successful write. Only one
process may own the snapshot at a time; if ownership or loading fails, keep
normal model work available and fall back to collecting in memory, with a
visible diagnostic rather than overwriting an unreadable snapshot. A failed
periodic save leaves the last good snapshot in place and does not fail or
retry the model request. No SQLite or per-request durable journal.

Show when collection began if it does not cover the chosen dates. If disk
snapshots are off, show that history starts with this daemon run. Do not
present reporting coverage as proof that the checkpoint contains every request.

Preserve the [tree-local session loading rules](tree-local-sessions.md): no
opening other session trees or folding old event logs at startup, while
listing sessions, or while drawing the dashboard. A historical import, if
added, is a separate explicit action, not a hidden startup migration or part
of v1.

## 5. Access and implementation checks

Serve aggregates through a read-only, additive client RPC on the daemon's
normal authenticated workspace surface. Do not expose cross-session usage to
session-share guests, plugins, or agent tools. Any new wire types ship with
the protocol version, compatibility baselines, and references. Keep the view
out of clients connected to ephemeral or unsupported daemons. Use the
existing Quiet Ink client theme, and keep the breakdown and metric controls
usable on phones and by keyboard. The preview's 30-day chart uses labeled
five-day buckets; the collection keeps UTC days so this is only a display
choice.

1. Define the usage observation and additive arithmetic, with tests for mixed
   pricing, no priced data, zero price, token/price independence, and the
   covered-input cache denominator.
2. Implement the bounded in-memory aggregate and snapshot lifecycle. Test
   retention, zero interval, dirty saves, exclusive ownership, restart/restore,
   failed writes, and the final save on clean shutdown. Wire native, utility,
   and ACP completions without using replayed events. Test that context-only
   ACP observations don't inflate tokens and session loading is unchanged.
3. Expose the authenticated range query, then implement Workspace → Usage
   with empty, partial, and unpriced states. Browser-test filters, sorting,
   drill-down and narrow layouts, and verify guest access is denied.
