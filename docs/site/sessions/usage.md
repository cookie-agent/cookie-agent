# Usage and Cost

Cookie agent records normalized provider usage after every committed model
turn and completed internal-agent model request. Records include inclusive input
and output token totals and cache read or write counts when the provider reports
them. Anthropic cache creation maps to cache writes and cache reads map directly;
OpenAI `cached_tokens` maps to cache reads. GPT-5.6+ can additionally report
`cache_write_tokens`, which maps to cache writes when supplied by the provider
adapter. Cohere `cached_tokens` similarly records server-side automatic cache
reads. Providers that omit a field leave it unknown rather than estimating it.

The event log is the source of truth. Session rollups and their per-model rows
are rebuilt from the session's log when it is loaded and obey revert/fork
visibility. Session-tree rollups combine the selected session with all of its
delegated descendants, including descendants that have been evicted from memory.
There are no rollups across sessions: usage is always read for one session or
one session tree.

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

Each TUI section shows formatted totals and a per-model table. Models are
sorted by descending estimated cost, with unpriced models last, then by input
tokens and model name. Token counts use thousands separators, cache hit rates
use one decimal place, and costs use two decimal places at or above one cent
and four below it. Use the arrow keys, Page Up, Page Down, or the mouse wheel
when the panel content exceeds its viewport.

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
