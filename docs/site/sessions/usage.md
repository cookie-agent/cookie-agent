# Usage and Cost

Cookie agent records the usage the provider reports after every model
request, internal agents' included: input and output tokens, and cache reads
and writes when the provider reports them. A count the provider leaves out
stays unknown rather than estimated. A session's totals come from its log,
so they follow reverts and forks; a session tree's totals add every
subagent under it. For activity across sessions, use the
[Workspace dashboard](#workspace-dashboard).

Open `/usage` in the TUI to compare the selected session with its session-tree
totals; the web client's **Usage** sheet shows both too. Programmatic clients
can call `session.usage`, with `tree: true` for the tree. Cache hit rate is cache-read
tokens divided by inclusive input tokens (uncached input plus cache reads and
cache writes), counted over the requests whose provider reported cache reads: a
request that says nothing about the cache is left out rather than counted as a
miss. The rate is unavailable (`n/a` in the TUI, a dash on the web) when no
request reported cache reads or there was no input; an explicitly reported zero
remains a 0% hit rate. The web sheet gives the token counts behind the rate
under it.

Each section shows totals and a per-model table (see the
[TUI's usage dashboard](../clients/tui.md#usage-dashboard)).

When a request is priced, the assistant block's closing footer includes its
estimated cost after generation speed and context usage. The bottom bar shows
the selected session total in the TUI, and the title bar's context badge in
the web client; clicking it opens `/usage`. Unpriced costs are
omitted from both locations.

Cost is always optional. Managed models use the selected models.dev catalog
price tier for each request's reported input-token context size. Model-specific
entries under `[providers.<provider>.models.<model>.pricing]` supply
prices for custom models or override catalog prices, as described in the
[model pricing reference](../extend/providers.md#model-pricing).
The precedence is config override, catalog, then no cost. An aggregate remains
unpriced when any used model lacks a required rate or when a provider omits a
usage split needed to apply a distinct cache or reasoning price.

Cache economics are model-specific. In particular, current GPT-5.6+ pricing
charges reads and writes differently, while earlier OpenAI models use
model-tier-dependent cached-input discounts. The selected catalog model's
`cache_read` and `cache_write` rates, or explicit pricing overrides, are the
authoritative inputs to Cookie agent's estimate; do not assume a fixed cached
discount.

Usage events stamp the request price selected when the request completes.
Footers and rollups preserve those stamps, so later pricing changes do not
rewrite already stamped costs. An unpriced stamp also remains unpriced after
configuration or catalog changes, and a rollup containing such a record has
no complete estimated-cost total.

To evaluate prompt caching, compare equivalent workloads before and after
changing `[providers.<id>.cache]`. Track `cache_hit_rate` after the first turn and
`estimated_cost_usd` over the whole session. Providers that expose writes may
report them when a prefix is first cached and reads on later matching requests;
compare totals only after enough repeated-prefix turns to amortize any write and
storage charges. Use the provider's off configuration as the baseline: set all
Anthropic or Bedrock `system`, `tools`, and `rolling` values to `"off"`; for
OpenAI GPT-5.6+, use `mode = "explicit"` with both placements false. Gemini
caching is always implicit and has no off control. Disabling authored cache
placements is not a guarantee that provider-managed cache activity or billing
stops; use the reported usage rather than assuming zero reads or writes.

## Workspace dashboard

Open **Workspace → Usage** in the web client connected to a persistent
`cookie daemon`. This dashboard counts completed work across sessions, grouped
by executing agent, resolved model, or provider. Select the last 7 or 30 UTC
days and filter by project or provider. ACP activity appears under the
reporting agent’s name (for example, **codex (ACP)**), not a guessed upstream
provider. Open a breakdown row for attribution and token details.

A **Priced subtotal** includes only known prices; unpriced work is not free.
Token totals include reported counts regardless of pricing. Cache hit rate
uses only input with a reported cache-read count, so missing cache data is
not a miss. An external agent can report a cost without reporting tokens or
an attributable model; the dashboard does not treat its context-window size
as metered usage. Estimates are not provider bills.

Collection starts with new work, not with a scan of old session logs. A
restart loads the last snapshot if enabled, so a crash can lose work since
that checkpoint. See [`[usage]`](../engine/sessions.md#usage) for how often
it is saved, and memory-only mode.
