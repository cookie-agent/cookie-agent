# Workspace Usage: cost, tokens, and caching across sessions

Status: approved to implement (2026-12-09). Not shipped. See the
[interactive preview](usage-dashboard/preview.html) for the desktop and phone
layouts with sample data.

## 1. Scope

Add **Workspace → Usage** in the web client for the connected daemon's session
store. Start with the last seven UTC calendar days (including today); also offer
30 days and a project filter. Show cost in USD, inclusive input and output
tokens, prompt-cache hit rate, and token-reporting coverage. A trend switches
between cost, tokens, and cache rate. A sortable breakdown switches between
**By agent** and **By model**; opening a row shows the other dimension and its
token split. These controls all use the same selection and accounting rules.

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
  harness's agent ID. Do not infer the upstream provider/model from the
  selected model or event label: use an **Unknown model** bucket for activity
  that cannot be attributed. Do not split an ACP round across upstream models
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
with no priced observations displays **—**, including in per-agent and
per-model rows. An explicitly recorded zero price is a price. A chart bucket
with no priced observation is missing, not a zero-cost observation. Cost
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

## 4. Collection and access

Start recording new activity from rollout. Persist a compact usage projection
separate from session history, with an earliest collection time the client can
show. A selected date range earlier than collection must be labeled as such.
Records need quantities, price provenance, attribution, and a stable key for
retries, not prompts, tool payloads, transcript text, secrets, or artifacts.
Collect at completion/commit boundaries and persist retry-safe (no duplicate
usage from replay or restart); use a storage primitive that is safe across
processes sharing the same data root. Expose collection failures or gaps
rather than claiming complete coverage. Usage collection must not prevent
otherwise successful model work if the separate projection fails.

Preserve the [tree-local session loading rules](tree-local-sessions.md): no
opening other session trees or folding old event logs at startup, while
listing sessions, or while drawing the dashboard. Queries read only the
usage data for the requested bounded range. A historical import, if added,
is a separate explicit action, not a hidden startup migration or part of v1.

Serve aggregates through a read-only, additive client RPC on the daemon's
normal authenticated workspace surface. Do not expose cross-session usage to
session-share guests, plugins, or agent tools. Any new wire types ship with
the protocol version, compatibility baselines, and references. Keep this page's
navigation out of builds/servers that do not provide the endpoint. Use the
existing Quiet Ink client theme, and keep the breakdown and metric controls
usable on phones and by keyboard. The preview's 30-day chart uses labeled
five-day buckets; the collection keeps UTC days so this is only a display
choice.

## 5. Implementation order and checks

1. Define the usage observation and additive arithmetic, with tests for mixed
   pricing, no priced data, zero price, token/price independence, and the
   covered-input cache denominator.
2. Persist observations and wire native, utility, and ACP completions. Verify
   replay, duplicated writes, and restarts do not double-count; verify context
   observations are excluded and faults do not break a turn. Test date and
   project boundaries and that reading usage neither loads nor locks other
   session trees.
3. Expose the authenticated range query, then implement Workspace → Usage
   with empty, partial, and unpriced states. Browser-test filters, sorting,
   drill-down and narrow layouts, and verify guest access is denied.
