# Compaction

Compaction reduces a long session history to a checkpoint. Internal compaction
keeps a budgeted tail of recent messages unchanged and summarizes everything
before it; the summary replaces those older messages in model context, and the
original saved log is preserved. On a Responses provider, provider-native
compaction runs beside it and the checkpoint also stores the opaque window the
provider returned.

## Native provider compaction

Every model on a Responses adaptor compacts natively by default: OpenAI
Responses, whether the managed `openai` provider, an OpenAI-compatible gateway,
or a credential-less endpoint, and Azure OpenAI Responses when the provider's
`setup` table has `model`, `version`, and `deployment_type`, which scope the
window to an explicit deployment. Azure without them, and every other adaptor,
compacts with the summary alone. Set `compaction = "unsupported"` on a
[model override](../extend/providers.md#provider-fields), or on a custom model's
capabilities, to turn native compaction off for that model.

**Native compaction runs beside the summary.** When a checkpoint is due, the
engine calls the provider's compact endpoint and the internal compaction agent
at the same time:

- both succeed: the checkpoint holds the summary and the window;
- native fails: the checkpoint holds the summary alone, and the failure may mark
  the provider (below);
- the summary fails: nothing is committed, even when native succeeded. Every
  checkpoint carries a summary.

A failed native call costs only its own time, which overlaps the summary.
Cancelling compaction cancels both calls, and compaction hooks see one
compaction.

**The window serves only its own model.** A request whose model has the same
provider ID and model ID as the window, on the same adaptor, sends the window
with the messages after it. A variant change keeps the window. Every other
request, on another model, another provider, or a provider marked as rejecting
windows, uses the summary and its recent messages instead. Switching models in
the picker, or a fallback chain moving to its next model, therefore continues
on the summary. The window also keeps its exact scope (its endpoint and
account): a window whose scope the adaptor no longer accepts, after an endpoint
change for example, is passed over for the summary too.

A window has a 32 MiB cap; `max_summary_bytes` applies only to the summary. A
window keeps no independent recent-message tail. The next native compaction is
seeded with the window when the model can use it. Neither native nor internal
compaction rereads files.

### In-stream compaction

A model with `compaction = "in-stream"`, and every [ChatGPT](../extend/providers.md#chatgpt)
model, compacts inside its own requests instead of with the standalone call:

- **The server compacts at the trigger.** Each request carries
  `context_management` with `compact_threshold` set to the
  [trigger threshold](#the-trigger-threshold). When the rendered input
  reaches it, the server compacts before it answers and streams `compaction`
  items beside the answer.
- **The items travel with their turn.** They are kept in the turn's native
  replay and sent back to the same model, which continues from them. Another
  model replays the turn without them, from the turns themselves.
- **A request starts at the latest item.** The item stands for everything
  before it, so the same model is sent the system prompt, the pinned context
  (`AGENTS.md`, memory, skills), the latest item, and what follows it.
- **A summary follows in the background.** Once the server compacts, the
  engine summarizes the session beside it, and commits a checkpoint whose
  window records the item. The same model reads from that window; another
  model reads the summary; the session's log then lets go of what came
  before. A summary that fails or finishes after a newer checkpoint has
  been recorded commits nothing.
- **The engine's own checkpoint is a backstop.** It waits until the latest
  turn's usage reaches halfway from the trigger to the input budget (85% of
  the budget with the default 70% trigger), so it fires only when the server
  did not compact. The context-length retry is unchanged.
- **No standalone call.** Such a model declares compaction unsupported, so
  the backstop's checkpoint holds the summary alone.

### The provider record

The daemon remembers, per provider ID, what native compaction answered, in
`native-compaction.json` in its data folder (`~/.cookie-agent` by default):

- **`unsupported`**: the compact endpoint answered definitively that the
  provider has no native compaction: HTTP 404, 405, or 501, or a refusal naming
  the compaction item (an adaptor that cannot build the compact request counts
  too). Native compaction is not attempted; stored windows still serve.
- **`rejects_windows`**: the provider refused a request that carried a window
  (below). Native compaction is not attempted, and requests use the summary
  instead of stored windows.

Transient failures (timeouts, rate limits, 5xx other than 501, network errors)
and authentication errors mark nothing. An entry expires after 7 days, and is
dropped when the provider's configuration (its source, endpoint, recipe, setup,
or authentication method) changes. There is no option to force native
compaction past an entry: delete the file, or change the provider's
configuration. The configuration status (`/config` in the TUI, `cookie config`,
and the web client's configuration view) lists each entry with its reason and
age.

**A window refused at request time.** When the provider answers a request that
carried a window with a 400 or 422 naming the compaction item or its encrypted
content (OpenAI answers an unusable compaction item with
`invalid_encrypted_content`; a gateway without compaction support typically
names the `compaction` item type or the `encrypted_content` field), that request
fails with the provider's error, as any refusal does, and the provider is
marked `rejects_windows`. The next request, in that session or any other, uses
the summary. A refusal that names neither marks nothing.

## The trigger threshold

Triggers are measured against the model's **input budget**, the number of
tokens a request may occupy:

```text
input_budget = model_input_limit                     when the model declares one
input_budget = model_context_limit - output_reserve  otherwise
output_reserve = min(max_output_tokens, 32000, model_context_limit / 2)
```

Catalog models take the input limit from models.dev `limit.input` when it is
narrower than the context window (for example `gpt-5`: 400,000 context,
272,000 input); custom models declare it as `capabilities.input_tokens`.
`max_output_tokens` is the output cap the run sends (see
[agent limits](../extend/agents.md)), by default the model's full output limit. The
reserve is capped at 32,000 tokens so a large output limit does not claim a big
share of the window, and at half the context so a model whose output limit
equals its context window keeps a usable budget.

By default, compaction uses a proportional trigger:

```text
trigger_tokens = input_budget * percent / 100
```

`percent` defaults to 70, so a model with a 200,000-token context window and a
64,000-token output limit triggers at 117,600 tokens, and `gpt-5` at 190,400. Valid percentages are 1 through 99; 100 is rejected
because compaction at the model limit does not preserve useful request
headroom.

The fixed-buffer form preserves the earlier behavior:

```text
trigger_tokens = input_budget - buffer_tokens
```

This subtraction saturates at zero. If the buffer equals or exceeds the input
budget, the trigger becomes 0 and automatic compaction is disabled for that
model.

Before each model request, the engine compares the input + output tokens the
provider reported for the latest model turn against the threshold, and compacts
when they reach it. Usage recorded before the latest checkpoint is ignored, so a
fresh checkpoint waits for the next reported turn. Messages added since the
latest turn, such as a new prompt or steering input, are not counted until the
provider reports them, and they are kept verbatim only when they fit the recent
history budget (see step 2 below). If a request still exceeds the provider's
context length, the engine compacts once regardless of the threshold and
retries.

## What happens when it triggers

1. **Native call.** On a model that compacts natively, and a provider the
   record does not mark, the native call starts beside the summary and
   compacts the whole history the model currently sees. When that history
   is larger than the model's context less the summary's output allowance,
   bulky tool outputs are elided in the saved log first
   (`tool_output_elided`).
2. **Recent messages.** The engine keeps the most recent messages word for
   word, up to `min(keep_recent_tokens, input_budget / 4)` tokens and what
   still fits after the checkpoint beside the system prompt, pinned context,
   summary, and output reserve. A tool call and its result are never split;
   when the newest such group does not fit, no recent messages are kept.
   `keep_recent_tokens = 0` keeps none.
3. **Summary request.** The internal `compaction` agent (see
   [Internal agents](../extend/agents.md#internal-agents)) receives only what
   the checkpoint replaces: the history before the recent messages,
   including any earlier summary. The request keeps the session's own
   system prompt, pinned context, and tool definitions, so it reads the
   session's prompt cache; the compaction prompt rides in a trailing
   message. A tool call instead of text counts as a failure.
4. **One retry when it is too long.** If the provider refuses the summary
   request as too long for its context, it is retried once without the tool
   definitions, with each tool result replaced by a marker naming the
   `read_artifact` call that reads it back, and the output of earlier
   `read_artifact` calls left out. Only the request changes: the saved log
   and the recent messages stay as they were. Other failures try the agent's
   next model instead.
5. **Summary.** The agent writes a structured checkpoint with fixed sections
   (objective, requirements, decisions, work state, files, commands and
   errors, next step, important context), merging an earlier summary into
   it. An authored `compaction.md` can extend or replace this prompt with
   [placeholders](../extend/agents.md#internal-agent-prompt-placeholders),
   and the user's focus text is added to it. It must return text only, at
   most `max_summary_bytes`. Its output cap is the run's `max_output_tokens`
   unless `compaction.md` sets `limits.max_output_tokens`. The built-in
   prompt's timeout is 3 minutes; an authored `compaction.md` uses its
   `limits.timeout_ms`, or the 30-second internal-agent default.
6. **Checkpoint.** A `context_checkpoint_committed` event records the
   summary, the native window beside it when the native call succeeded,
   and where the recent messages start. It also records the `AGENTS.md` of
   every coding attachment as it was when compaction started (its size
   counts in the budgets), so the context before the conversation is
   composed afresh. Nothing reads files again; what cannot be read, such as a
   machine that is away, is recorded as it was. Memory is not read again:
   the summarizer reads the memory turn like the rest of the conversation,
   and the summary carries what matters of it. Since 2026-12-16 a compaction
   leaves memory to its summary this way; a checkpoint from before keeps the
   memory turn it recorded before the conversation.

While compaction runs, the transcript shows a divider with how long it has
run, how many messages wait, a chip per job (the native window and the
backup summary, or the summary alone) that turns ✓ when it finishes, and
**Cancel**. When the checkpoint is committed, the divider reads `Context
compacted` and says what the session's current model continues from: the
provider's native window, or the summary when there is no window, it is
for another model, or the native call failed. Its link opens the summary.
A failed summary leaves a `Compaction failed` divider with the reason and
**Retry**. See [the compaction divider](../specs/compaction-divider.md).
A compaction that a daemon restart cut off is recorded as interrupted
when the session is opened again.

Automatic compaction stops after three consecutive failures in a run, with
one diagnostic; a checkpoint resets the count.

## Context after an internal checkpoint

The next request assembles context in this order:

1. System prompt and tool definitions.
2. The `AGENTS.md` turn the checkpoint recorded, and a memory turn only when
   a run took a [snapshot](memory.md#what-the-model-sees) after the
   checkpoint, or the checkpoint is from before 2026-12-16.
3. Summary of everything before the retained suffix.
4. Recent original messages retained unchanged, followed by any new messages.

A loaded skill is a turn like any other: in the retained suffix it stays where
it was loaded, and before it the summary covers it. The model loads it again
when it needs it, and the body shows again. With retention disabled, or when the newest complete group
cannot fit, the recent suffix is absent and only the summary remains after the
turns before the conversation. The summary and the retained
suffix do not overlap. A request on the window's own model uses the window
and the messages after it instead of this summary-and-tail layout.

With [deferred tools](../reference/tools.md#deferred-tools), a checkpoint
folds the tools loaded before it: from the next request on they are declared
up front, and the model is told afresh what it can still load. The retained
messages keep calls to the folded tools, and lose the loader calls that
loaded them, the earlier announcements, and calls to tools the session no
longer offers; `tool_call` calls stay, since each ran a tool of its own.

## Before the cache expires

A provider keeps a session's prompt cache for a while after each request:
an hour for Anthropic's markers by default, 30 minutes for OpenAI's GPT-5.6
and later. A session that sits idle past that and then runs again writes
its whole context to the cache once more. With
[`[context_compaction.cache_expiry]`](../engine/models.md#before-the-cache-expires)
on, the daemon compacts such a session shortly before its cache expires.
The summary request reads the still-warm cache, and the next prompt caches
only the shorter context.

- **Which sessions.** With `mode = "scheduled"`, those a
  [scheduled job](scheduling.md) fires into after the cache expires; with
  `mode = "always"`, every idle one. A session that is running, held, too
  small for the floors, or already compacted since its last turn is left
  alone, and a job that fires before expiry reads the warm cache anyway.
- **When.** `min(slack, ttl / 5)` before expiry: five minutes before a
  one-hour cache, two before a ten-minute one. A timer that wakes after
  expiry (a suspended machine) compacts nothing.
- **Which TTL.** The one cookie sent: Anthropic and Bedrock markers,
  OpenAI's GPT-5.6 controls (`30m` or `12h`), or `24h` retention. A ChatGPT
  sign-in is assumed to keep 30 minutes. Anything else takes the model's
  `cache_ttl`, else `fallback_ttl`. Each usage event records the TTL it
  assumed (`cache_ttl` on `model_usage_recorded`).
- **ACP agents** compact with their own `/compact` command, and only when
  their declaration sets a [`cache_ttl`](../runtimes/tools.md#acp-agents).
- **It is not activity.** The compaction does not move the session up in
  the session list, does not restart the idle time after which it is paged
  out of memory, marks nothing unread, and sends no push notification. Its
  checkpoint says why it was made (`reason`), and both clients show it as
  "Compacted before the cache expired".
- **A failure** is recorded as a `cache_expiry_compaction` diagnostic and
  not retried until the session runs again.

Both clients show the cache's state in the session header as a flame with
the minutes left, or a snowflake and "cache expired"; see the
[web client](../clients/web.md) and the [TUI](../clients/tui.md).

## When an ACP agent takes over

An ACP agent reads only its own conversation. When a session's agent
changes to one after another agent's turns, cookie compacts the session for
it with no recent messages kept, so the summary covers everything, and
hands the summary to the agent's new session in its first prompt. The
checkpoint records `reason` `agent_switch`. After another ACP agent's turns,
that agent writes the summary in a fork of its own conversation, with the
compaction agent's prompt; otherwise, or when it cannot, the compaction
agent writes it on the model of the latest native run, else on its other
models and then `utility_model`. No provider window is made, and the
checkpoint need not shrink the context. See
[switching agents](../extend/acp-agents.md#switching-agents).

## Manual compaction

Choosing `/compact` in the [command palette](../clients/tui.md#command-palette) forces a
checkpoint for the selected idle session. The palette then asks for an
optional focus, for example:

```text
preserve the parser decisions and failing test evidence
```

Press Enter with the prompt empty to compact without a focus. The focus text is
added to the compaction prompt (appended, or placed where an authored
`compaction.md` puts `{{focus}}`) so the summary emphasizes the areas you care
about. Steering remains available while
compaction runs; admitted pending inputs are promoted only after the checkpoint,
honoring any recalls made during compaction. A message sent to an idle session
that is compacting, from this or another client, waits for the compaction to
finish and then starts its run.

To stop a manual compaction, press Ctrl-C (or Esc twice) while the session shows
`compacting`, as you would to cancel a run; `session.compact.cancel` does the
same over the protocol. A cancelled compaction commits no checkpoint.

Manual compaction follows the same steps as automatic compaction.

## Troubleshooting

- **Native compaction stopped being used for a provider.** The provider record
  marked it. The configuration status (`/config` in the TUI, `cookie config`,
  or the web client's configuration view) names the provider, its state, the
  answer that marked it, and when. `unsupported` means the compact endpoint
  answered that it has none (for example HTTP 404 from a gateway that does not
  implement `/responses/compact`); `rejects_windows` means the provider refused
  a request that carried a compacted window, and requests now use the summary.
  The mark lifts after 7 days, when the provider's configuration changes, or
  when you delete `native-compaction.json` from the data folder (or its entry);
  compaction keeps working on the summary meanwhile.
- **A request failed with an encrypted-content error.**
  That request carried a window its provider refused; the provider is now
  marked `rejects_windows`, so send the message again and it goes out on the
  summary.

## Events

Compaction produces these event payloads:

- `internal_agent_started` / `internal_agent_finished` / `internal_agent_fallback`
  — the compaction agent invocation
- `internal_agent_text_delta` (live-only) — the summary as it streams
- `native_compaction_started` / `native_compaction_finished` (live-only) — a
  provider-native compaction call
- `context_checkpoint_committed` — the checkpoint with boundaries and budgets

See the [event reference](../reference/events.md#compaction-checkpoints) for
checkpoint retention fields.

## Configuration

The trigger, the summary's size, the recent messages kept, and compaction
before the cache expires are set in
[`[context_compaction]`](../engine/models.md#context_compaction).
