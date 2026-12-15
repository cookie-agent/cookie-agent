# Providers [providers]

Use `/connect` for a catalog-backed provider, or define a custom endpoint and
model below. Provider configuration lives under `[providers.<id>]` in
[config.toml](../engine/configuration.md). The authored map defaults to empty; managed
providers can still be available through the catalog and user provider store.

## Managed providers

`/connect` in the TUI, or `cookie connect --token <TOKEN>` against the daemon
(or set `COOKIE_DAEMON_TOKEN`), walks through provider setup and
authentication: choose the auth method, fill in its setup values (a region,
project, or resource name, shown and pre-filled from the stored connection),
then type the credentials, which are masked. Connections are stored in the
daemon's provider store (`~/.cookie-agent/providers/` on the daemon's
machine), not in `config.toml`. Setup is validated locally; the first model
request tests the credentials. A failed connect keeps what you typed in the
TUI's form, so it can be corrected and resent; a connect that raced a
catalog refresh is retried once when the provider's form did not change.
Errors name the cause, such as `missing_setup_field`, `missing_credential`,
or `custom_provider_not_store_backed` for a `[providers.*]` provider. Never
commit credential-bearing files.

At startup, the engine serves the validated catalog cache (or the bundled
catalog on first run) and refreshes `https://models.dev/catalog.json` in the
background right away, then hourly. Supported, non-deprecated text-output
models are included automatically. Catalog declarations are not probes of your
endpoint: account access, deployed model features, and billing may differ.
Models the catalog lists without tool calling are unsupported: they are listed
as unavailable with the reason `no tool calling` and are never selectable, by
any agent. Claude on Vertex AI (the
`google-vertex-anthropic` provider and any model routed to
`@ai-sdk/google-vertex/anthropic`) is unsupported: it needs the Anthropic
Messages `rawPredict` wire, which cookie-agent does not implement.

**To check for new models now**, choose **Refresh models** in the web client’s
**Settings › Providers** or in Cookie’s model picker. In the TUI, press **F5**
while browsing `/connect` or choosing a Cookie model in `/model`. The daemon
checks models.dev and, if you’re signed in, your ChatGPT plan’s model list.
You can keep using the current list during the check. A changed catalog reaches
other connected clients too; if a source is unavailable, its saved models stay
available. Refreshing does not sign you in, choose a different model, or restart
the daemon. An external ACP agent supplies its own models, so its picker has no
Cookie catalog refresh action.

This is a complete `config.toml` alternative to `/connect`, with credentials
supplied by the environment:

```toml
[providers.openai]
source = "models_dev"
api_key = "${env:OPENAI_API_KEY}"
```

Authored `api_key` or `auth_override` takes precedence over an eligible saved
connection, then no-auth access, otherwise the provider is unavailable.
In `/connect` (TUI and web client), a provider whose effective credentials
are an authored `api_key` or `auth_override`, with no required setup
missing, reads **configured in config.toml**. Its details say where the
credentials are; a stored connection can still be added for when they are
removed, but it is not used while they are there.
No-auth access applies to a catalog provider that declares no credential
variable, and to a local server: an authored provider whose endpoint
(`base_url`, else the catalog API URL) is on `localhost`, `127.0.0.1`, or
`::1`. Local catalog providers such as LM Studio stay unavailable until
authored, so `[providers.lmstudio]` with `source = "models_dev"` is enough to
use a running LM Studio. An authored `base_url` cannot inherit store
credentials or setup.
Endpoint selection uses authored `base_url`, catalog API URL, then family
default; setup-derived families retain their own routing.

Some catalog providers mix wires: zenmux, ofox, and opencode serve Anthropic,
Gemini, or Responses models next to OpenAI-compatible Chat ones, and a model
may pin its own catalog API URL. An authored `base_url` replaces the
provider-level API URL, and each model's endpoint follows these rules:

- A model without its own API URL, or with the provider's, uses `base_url`.
- A model API URL on the provider API's origin is rebased by path. With
  zenmux's `https://zenmux.ai/api/v1` and an Anthropic model at
  `https://zenmux.ai/api/anthropic/v1`, `base_url = "https://gw.example/api/v1"`
  sends that model to `https://gw.example/api/anthropic/v1`.
- When `base_url` does not end with the provider's differing path suffix
  (`v1` above), it is a gateway with its own layout and every model uses
  `base_url` itself, whatever its wire (`/chat/completions`, `/messages`,
  `/responses`, ...).
- A model API URL on another origin is a separate upstream and is kept.

To send a single model somewhere else, define it in a custom provider.

### Unavailable models

A catalog model that cookie cannot run stays visible with its reason instead of
disappearing. A model is unavailable when it is:

- **quarantined**: its models.dev record failed validation (for example
  `invalid_catalog_model_record`);
- **unsupported**: the record is valid but cookie has no way to drive it (for
  example an unknown protocol family or capabilities the endpoint cannot
  honor);
- **needs setup**: provider setup values such as a region or resource name are
  missing;
- **needs credentials**: no authored or stored credentials are available.

Where it shows:

- **Provider rows** in `/connect` explain a connected or configured provider
  that yields no usable models, for example `connected · no usable models:
  4 quarantined (invalid_catalog_model_record)`. An unconfigured provider is
  flagged only when connecting could not help because every model is
  quarantined or unsupported.
- **Provider details** (`Enter` on a row) count every kind, list each
  unavailable model of a configured provider with its reason, and show the
  models.dev documentation URL and environment variable names.
- **The model picker** lists configured providers' unavailable models as a
  dimmed `Unavailable (N) — not selectable` group below the selectable models.
- **The connect form** shows `Docs: <url>` and, for single-API-key providers, a
  config line such as
  `[providers.kimi] source = "models_dev", api_key = "${env:KIMI_API_KEY}"`.
  cookie never reads those environment variables on its own; only the authored
  `${env:NAME}` interpolation does.
- **The catalog line** at the top of the `/connect` panel names the catalog
  source (network, cache, or bundled bootstrap), an age warning after 7 or 30
  days, quarantine counts, and the last refresh error.
- **The CLI**: `cookie connect` lists model counts per provider and prints the
  unavailable models, docs URL, and config alternative in the provider details.
  `cookie run --model <provider/model>` names the reason when that model is
  unavailable.

Per-model reasons are listed only for providers you configured (authored or
stored); unconfigured providers report counts alone.

### Provider fields

| Key | Type | Default | Description |
|---|---|---|---|
| `source` | string | *(required)* | Must be `"models_dev"`, or `"chatgpt"` for the built-in [ChatGPT](#chatgpt) provider, which takes only `headers` and `models`. |
| `base_url` | string | *(none)* | Override of the provider-level API URL; per-model catalog endpoints follow the rules above. Must be `https`, or `http` to `localhost`, `127.0.0.1`, or `::1`. Requires same-definition auth (`api_key` or `auth_override`) unless it is such a loopback URL, and never inherits provider-store setup or credentials. Forbidden for families that compute their endpoint from setup (Vertex, Bedrock, Azure). |
| `setup` | map of string values | empty | Setup fields the provider recipe requires (for example `project`, `location`, `region`, `resource_name`). Azure Responses compacts natively only with `model`, `version`, and `deployment_type`. Interpolates `${env:NAME}`. |
| `api_key` | string | *(none)* | Single-secret default auth. Allowed only for providers whose default method is an unambiguous single API key. Interpolates `${env:NAME}`. |
| `auth_override` | table | *(none)* | Explicit auth method override. Mutually exclusive with `api_key`. |
| `cache` | table | family default | [Prompt-cache policy](#prompt-caching) matching the resolved adaptor family. |
| `headers` | map of strings | empty | Provider request-header overrides. |
| `models` | map | empty | Sparse per-model overrides: `enabled`, `display_name`, `model_id`, `generation_options`, `adaptor_options`, `variants`, `default_variant`, `compaction`, `deferred_tools`, `reasoning_binding`, `cache_ttl`, `headers`, `pricing`. Unmentioned catalog models remain available. Cannot invent models or directly change catalog capabilities. |

Every model on a Responses adaptor compacts natively by default (see
[native compaction](../sessions/compaction.md#native-provider-compaction)):
OpenAI Responses, official, compatible, or credential-less, and Azure OpenAI
Responses when `setup` has `model`, `version`, and `deployment_type`. Within a
model override, `compaction = "unsupported"` turns native compaction off for that
model. `"openai-responses-compact"` and `"azure-responses-compact"` are still
accepted and redundant: they mean the default, on any recipe. A variant that
switches `request_endpoint` compacts natively when its own adaptor does.
Frozen manifests store the compiled native/unsupported capability, not this
setting string. The removed `"v1"` fails with an error.

`compaction = "in-stream"` asks an OpenAI Responses model for server-side
compaction inside its own requests instead of the standalone compact call
(see [in-stream compaction](../sessions/compaction.md#in-stream-compaction)).
It is the default of the [ChatGPT](#chatgpt) provider, where `"unsupported"`
turns it off. On a model that is not OpenAI Responses it is an error, and a
variant that leaves Responses through `request_endpoint` drops it.

Whether a model loads [deferred tools](../specs/deferred-tools-cookie.md) is
decided per model, in this order:

1. **`deferred_tools`** in a model override: `"native"` declares that the
   model loads deferred tools, `"unsupported"` that it does not. Any other
   value is an error. `"native"` on an adaptor that cannot load deferred tools
   (Gemini, Vertex, Bedrock, Cohere, OpenAI or Azure Chat Completions) is an
   error.
2. **models.dev's `dynamically_loaded_tools: true`** declares `native`. On an
   adaptor that cannot load, it is ignored.
3. **Automatic rules:**
   - A Claude model that Anthropic lists for tool search (Opus, Sonnet, and
     Haiku 4.5 and later, Fable, Mythos), on `api.anthropic.com`, is `native`.
   - OpenAI's own Responses and Azure OpenAI Responses are `native`.
   - Any other model on an Anthropic or Anthropic-compatible adaptor, a Claude
     model through a gateway included, is *attempted*: deferral is tried, and
     a rejected request falls back to
     [`tool_search` and `tool_call`](../reference/tools.md#deferred-tools).

Whether a model **binds its reasoning to its prefix** is decided per model
too. A model that binds accepts a replayed thinking block only while the
system prompt, the tools, and every earlier message are unchanged since the
block was made; cookie leaves out reasoning whose prefix changed before
sending, and asks Anthropic to drop any it missed
([frozen context spec](../specs/frozen-context.md)).

1. **`reasoning_binding`** in a model override: `"prefix"` declares that the
   model binds, `"none"` that it does not. Any other value is an error.
2. **Automatic rules:** a reasoning Claude model (a model ID starting
   `claude-`, or containing `anthropic.claude-` on Bedrock) on an Anthropic,
   Anthropic-compatible, or Bedrock adaptor binds, whatever its endpoint, so a
   gateway in front of Anthropic is covered. Every other model does not,
   including other models on Anthropic-compatible endpoints (Kimi, GLM,
   MiniMax).

A request with deferred tools that an attempted model refuses (any HTTP 400
or 422), or that a `native` model refuses naming deferral, is tried once more
with the deferred tools behind `tool_search` and `tool_call`. When that retry
succeeds, the daemon records the model in `deferred-tools.json` (see
[state kept beside the configuration](../engine/configuration.md#state-kept-beside-the-configuration))
and reaches its deferred tools that way until the entry expires.
   - Everything else, an OpenAI-compatible gateway included, is
     `unsupported`.

A model on an OpenAI-compatible Chat adaptor that is `native` loads tools the
way Kimi K3 does, with a system message carrying them. A variant that switches
`request_endpoint` decides again for its own adaptor.

`auth_override`:

| Key | Type | Description |
|---|---|---|
| `method` | string | One of the current auth method IDs (see below). |
| `values` | map of strings | Credential values keyed by credential field name (for example `api_key`, `access_token`, `access_key_id`, `secret_access_key`, `session_token`). Interpolates `${env:NAME}`. |

### Managed model overrides

Use `models.<model-id>` for a sparse override, not an allowlist. Unmentioned
models and omitted or empty variant maps retain catalog availability and
variants. An unknown catalog model ID is an error; use a custom provider to
define new models. Omitted `enabled` retains catalog behavior; `false` disables
the model. Capabilities cannot be authored on a managed override.

This complete file illustrates an override for the bundled catalog's `gpt-5`
model. Confirm availability in your runtime before making requests:

```toml
[providers.openai]
source = "models_dev"
api_key = "${env:OPENAI_API_KEY}"

[providers.openai.models.gpt-5]
generation_options = { max_output_tokens = 8192 }
default_variant = "base"

[providers.openai.models.gpt-5.variants.high]
generation_options = { max_output_tokens = 4096 }
```

Model overrides accept `enabled`, `display_name`, `model_id`, `generation_options`,
`adaptor_options`, `pricing`, `variants`, `default_variant`, `compaction`,
`cache_ttl`, and `headers`. `cache_ttl` is a duration such as `"1h"` saying how
long the provider keeps the model's prompt cache, for compaction
[before the cache expires](../sessions/compaction.md#before-the-cache-expires);
`"0s"` is a cache that never expires. It applies only where cookie sets no
TTL itself (Anthropic and Bedrock markers, OpenAI's GPT-5.6 controls or
`24h` retention win). Omitted fields retain catalog/base values. Display names and generation settings have
the same constraints as custom definitions. Variant and pricing rules are below.

### Catalog reasoning variants

Managed models get variants from the catalog's `reasoning_options`:

- Each effort level becomes a variant of the same name (`low`, `high`, `max`, ...).
- A toggle becomes `off` and `on`; `on` is dropped when a supported effort or
  budget variant already turns reasoning on.
- A token budget becomes `high` (half the usable maximum, at least the catalog
  minimum) and `max`, but only when the model has no effort level the wire can
  send: a model gets one set of levels, and effort wins (Claude Opus 4.5 and
  the Claude 4.6 models list both and get only their effort levels). The usable
  maximum is the catalog maximum capped at 31,999 tokens and at the output
  limit less 4,096 tokens kept for visible output (a 32K-output model's `max`
  is 27,904). When `high` would equal `max`, only `max` is made. A dynamic
  minimum (`-1`) also adds `budget-auto`.

Variants the selected wire cannot express are dropped. Wire mapping by family:

| Family | Effort | `off` | `on` | Budget |
|---|---|---|---|---|
| Anthropic and Anthropic-compatible | `thinking = {type = "adaptive", display = "summarized"}` plus `output_config.effort` | `thinking = {type = "disabled"}` | adaptive, summarized | `thinking = {type = "enabled", budget_tokens = N, display = "summarized"}` |
| Claude on Bedrock Converse | `additionalModelRequestFields` `thinking = {type = "adaptive", display = "summarized"}` plus `output_config.effort` | `thinking = {type = "disabled"}` | adaptive, summarized | `thinking = {type = "enabled", budget_tokens = N}` |
| Other Bedrock Converse models | `reasoningConfig.maxReasoningEffort` | `reasoningConfig.type = "disabled"` | `reasoningConfig.type = "enabled"` | `reasoningConfig.budgetTokens` |
| OpenAI-compatible Chat | `reasoning_effort` | provider switch below | provider switch below | not sent |

Claude models before 4.6 accept only manual budgets, so their effort and `on`
variants send an enabled budget of half the output room above those 4,096
visible tokens (1,024 to 16,000 tokens) instead of adaptive thinking. Claude
on Bedrock follows the same rules and requires its signed thinking to be
replayed, so its native replay is `required`.

The Anthropic wire sends `max_tokens` as visible output plus the thinking
budget, and the total may not exceed the model's output limit. Requests send
the full output limit (or a smaller agent cap) as visible output, so with a
manual budget the visible output is lowered to `output limit - budget` when it
would not otherwise fit; a smaller agent cap that fits is kept.

OpenAI-compatible providers get `off`/`on` only where the provider documents a
thinking switch: `thinking = {type = "disabled" | "enabled"}` for DeepSeek,
Z.ai/Zhipu GLM, and Volcengine Ark; `enable_thinking = false | true` for
Alibaba Cloud Model Studio (`alibaba`, `alibaba-cn`); and
`reasoning_effort = "none"` for Kimi Code, which has no `on` variant. Kimi Code
serves thinking-off K3 requests with its K2.8 Preview model. Other providers,
including Moonshot, get no toggle variants.

## ChatGPT

The built-in `chatgpt` provider, shown as **Codex / ChatGPT**, runs models
on a ChatGPT plan (Go, Plus, Pro, Business, and others) through OpenAI's
[Sign in with ChatGPT](https://developers.openai.com/siwc) token sharing,
with no API key and no per-token billing. It is not in models.dev: its
models are the ones the signed-in plan lists.

**Sign in** from `/connect` in the TUI, the web client's provider list, or
`cookie connect chatgpt`, and choose **Continue with ChatGPT**. The first
sign-in registers cookie with OpenAI as **Cookie Agent**, which then appears
in ChatGPT's connected apps.

- The browser returns to `http://127.0.0.1:<port>/auth/callback`. The TUI and
  `cookie connect` listen for it on the machine they run on, so a daemon on
  another machine works the same way.
- When the browser runs somewhere else, the page it returns to fails to
  load: paste that page's address into the sign-in.
- A web page the daemon serves from `127.0.0.1` or `localhost` shares the
  daemon's machine, so the daemon catches the redirect itself.

**What is stored.** The tokens live beside the provider store, in
`~/.cookie-agent/providers/chatgpt-sign-in.json`, and the plan's model list
in `chatgpt-models.json` there. The provider store keeps only the account.
Access tokens last an hour and refresh on their own; a daemon refreshes at
least daily, so the 30-day refresh token stays valid while it is idle. When
a sign-in can no longer refresh, the provider says **sign-in expired: sign
in again**, its models fail with that reason, and signing in again restores
them. Disconnecting signs out and revokes the sign-in.

**Compaction.** The route refuses the standalone `/responses/compact`, so
ChatGPT models compact in the stream: each request asks the server to
compact once its input reaches the configured trigger (see
[in-stream compaction](../sessions/compaction.md#in-stream-compaction)).

**Models.** The list comes from the account's `GET /v1/models`: at sign-in
and hourly after. Codex's `ultra` reasoning (its multi-agent mode) is left
out. Requests never send `max_output_tokens`, `temperature`, `top_p`,
`truncation`, `user`, `service_tier`, or prompt-cache retention, which the
route refuses; a setting that names one is dropped with a warning.

**Cost.** Usage estimates price each model at the models.dev `openai` rates of the
same model, unless its [`pricing`](#model-pricing) is configured; a model
OpenAI's catalog does not list stays unpriced. The plan is not billed per
token, so these show what the same use would cost on the API.

**Usage limits.** A plan that has reached its limit answers with
`subscription_sharing_usage_limit_exceeded`, which is not retried. OpenAI
gives no reset time; ChatGPT's settings show the plan's usage.

`[providers.chatgpt]` is optional, and only `source = "chatgpt"` with
`headers` and `models` (managed model overrides) is accepted:

```toml
[providers.chatgpt]
source = "chatgpt"
models = { "gpt-6-luna" = { display_name = "Luna" } }
```

`source = "chatgpt"` names this provider and no other, and the `chatgpt` ID
accepts no other source. `api_key`, `auth_override`, `base_url`, `setup`, and
`cache` are refused: ChatGPT is signed in, not configured.

## Custom providers

Custom providers are config-only, never appear in `/connect`, and never use
the provider store. Any valid provider ID is allowed; on collision with a
catalog provider ID the custom definition takes precedence.

### Custom model example

Complete `config.toml` for an illustrative endpoint. Replace the URL, model ID,
limits, and capability declarations with those of your actual service. The
reasoning-only variants inherit sampling and endpoint settings from the base:

```toml
[providers."custom.example"]
source = "custom"
endpoint = "https://api.example.invalid/v1"
adaptor = "openai-compatible"
auth = { method = "bearer-api-key-v1", values = { api_key = "${env:CUSTOM_API_KEY}" } }

[providers."custom.example".models."example-model"]
display_name = "Example Model"
model_id = "backend-model-v1"
generation_options = { temperature = 1.0, top_p = 0.95, max_output_tokens = 4096 }
adaptor_options = { request_endpoint = "completions" }

[providers."custom.example".models."example-model".capabilities]
input = ["text"]
output = ["text"]
context_tokens = 32768
output_tokens = 4096
reasoning = true
temperature = true
top_p = true
seed = false
media = {}

[providers."custom.example".models."example-model".variants.low]
reasoning = { type = "effort", value = "low" }

[providers."custom.example".models."example-model".variants.medium]
reasoning = { type = "effort", value = "medium" }

[providers."custom.example".models."example-model".variants.xhigh]
model_id = "backend-model-high-v1"
reasoning = { type = "effort", value = "xhigh" }
```

The local selection key is `custom.example/example-model`. The base, `low`, and
`medium` variants send `backend-model-v1`; `xhigh` sends `backend-model-high-v1`.
All variants still inherit the base sampling and endpoint settings unless
overridden. No default variant is selected by this example.
Setting an effort requests that behavior; parsing or HTTP acceptance does not
prove that the backend implements distinct effort levels.

For a local service, change `endpoint` to its loopback base URL, such as
`http://127.0.0.1:11434/v1`, and use
`auth = { method = "no-auth-v1", values = {} }`. Compatible Responses supports
tools and native replay with no auth when explicitly declared and supported by
the server; it is not restricted to a tool-less text-only legacy path.

### Provider fields

| Key | Type | Default | Description |
|---|---|---|---|
| `source` | string | *(required)* | Must be `"custom"`. |
| `endpoint` | string | *(required)* | Absolute, query-free URL. Must be `https`, or `http` to `localhost`/a loopback address. Interpolates `${env:NAME}`. |
| `adaptor` | string | *(required)* | Protocol adaptor ID (see below). |
| `setup` | map of string values | empty | Adaptor-required setup fields (Vertex `location`/`project`/`resource`, Bedrock `region`, Azure `api_version`/`deployment`). Interpolates `${env:NAME}`. |
| `auth` | table | *(required)* | Typed auth definition (see below). |
| `headers` | map of strings | empty | Public provider request-header overrides. Supports environment and session templates. |
| `cache` | table | adaptor default | [Prompt-cache policy](#prompt-caching) matching `adaptor`. |
| `models` | map | *(required)* | At least one custom model definition. |

### Authentication and adaptors

Custom `auth` accepts required `method` and `values`, plus optional `parameters`
(empty by default). Each method requires exactly the listed credential fields;
only `api-key-header-v1` accepts parameters.

| Method | Credential fields in `values` | Additional requirement |
|---|---|---|
| `no-auth-v1` | Empty map | No parameters |
| `bearer-api-key-v1` | `api_key` | Bearer header |
| `api-key-header-v1` | `api_key` | `parameters = { header_name = "x-api-key" }` or `"api-key"` |
| `anthropic-api-key-v1` | `api_key` | Anthropic key header |
| `google-api-key-header-v1` | `api_key` | Google key header |
| `oauth-access-token-v1` | `access_token` | Caller-supplied access token |
| `aws-sigv4-credentials-v1` | `access_key_id`, `secret_access_key`, optional `session_token` | SigV4 signing |
| `azure-api-key-v1` | `api_key` | Azure key header |

| Custom adaptor | Allowed auth methods | Required setup |
|---|---|---|
| `openai-compatible` | Bearer, API-key-header, no-auth | None |
| `openai-chat`, `openai-responses` | Bearer, no-auth | None |
| `anthropic`, `anthropic-compatible` | Anthropic API key | None |
| `google-gemini` | Google API key | None |
| `google-vertex-gemini` | OAuth access token | `project`, `location`; `resource` defaults to `publishers/google` |
| `aws-bedrock-converse` | AWS SigV4 | `region` |
| `azure-openai-chat`, `azure-openai-responses` | Azure API key | `deployment`, `api_version` |
| `cohere-v2-chat` | Bearer | None |

The short auth labels above refer to the full method IDs in the preceding table.
Managed providers instead use their catalog family recipes, including their
setup fields and allowed methods; `/connect` presents that exact form.
Vertex, Bedrock, and Azure compute routes from setup and reject arbitrary
managed `base_url` overrides. Custom endpoints must satisfy the selected
adaptor's route constraints too.

The `anthropic` adaptor and the managed `anthropic` provider send
`anthropic-version: 2026-10-21`. That version rejects `temperature`, `top_p`,
and `top_k`, so their models have no sampling capabilities: declaring
`temperature` or `top_p` as true, or setting either in `generation_options`, is
a load error. The `anthropic-compatible` adaptor and the other managed
Anthropic-protocol providers send `2023-06-01` and keep sampling; a custom
provider that needs sampling on Anthropic's own API uses
`anthropic-compatible`.

### Model fields

Custom model definition under `[providers."custom.x".models."<model-id>"]`:

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Whether the model is compiled into the runtime. |
| `display_name` | string | *(required)* | Nonblank, at most 512 bytes, no control characters. |
| `model_id` | string | inherited | Provider request identifier, independent of the local selection key; see [Request model identity](#request-model-identity). |
| `capabilities` | table | *(required)* | Explicit capability declarations (see below). |
| `generation_options` | table | empty | Generation settings (see below). |
| `adaptor_options` | table | empty | Typed adaptor-specific settings (see below). |
| `pricing` | table | absent | Whole-model rate override, including an explicitly empty rate set. |
| `cache_ttl` | duration string | absent | How long the provider keeps the model's prompt cache, such as `"1h"`; `"0s"` never expires. Used for compaction [before the cache expires](../sessions/compaction.md#before-the-cache-expires) where cookie sets no TTL itself; absent, `[context_compaction.cache_expiry] fallback_ttl` applies. |
| `headers` | map of strings | empty | Model request-header overrides. Variants accept the same header map. |
| `variants` | map | empty | Implicit variant creation or sparse overrides. |
| `default_variant` | string | *(none)* | `"base"` or a named variant that must exist in `variants`. |

### Request model identity

Optional `model_id` is accepted on custom models, managed-model overrides, and
variants. Later supplied values win:

1. Provider-supplied identifier, normally the catalog/model key; custom Azure
   uses its configured `setup.deployment` as the fallback.
2. Model-level `model_id`.
3. Variant-level `model_id`.

Omission inherits. Values must be nonempty, at most 2,048 bytes, without control
characters or surrounding whitespace, and valid for the selected adaptor's
request route. Wire identifiers are not restricted to local alias syntax.
OpenAI-style and Messages requests use the resolved model field; Gemini and
Vertex use it in their model resource, Bedrock in its model path, and Azure in
its deployment/model mapping. Resource restrictions still apply: for example,
Gemini requires a bare model ID rather than a `models/` prefix, slash, colon,
query, fragment, or whitespace. Unsupported route/identifier combinations fail
when constructing the executable model, rather than ignoring the override.

Changing `model_id` does not rename the local model, change its pricing lookup,
modify catalog membership, or infer new capabilities. A managed alias must still
name an existing catalog entry. The selected effective wire ID and endpoint are
frozen with the executable settings, so reconstruction preserves them even when
the current configuration or catalog changes.

### Capabilities and media

Custom fields are required unless a default or omission rule is stated below.

| Key | Type | Description |
|---|---|---|
| `input` | array of strings | Nonempty modalities: `text`, `image`, `audio`, `pdf`, `video`; subject to adaptor support. |
| `output` | array of strings | Currently only `["text"]` is supported. Structured JSON is text, not a separate modality. |
| `context_tokens` | integer | Context window in tokens; must be greater than zero. |
| `input_tokens` | integer | Optional input-token limit for providers that document one below the context window; must be greater than zero and at most `context_tokens`. Omitted, the input budget is the context window less `min(output cap, 32000, context_tokens / 2)`. Compaction triggers against this budget. |
| `output_tokens` | integer | Maximum output tokens; must be greater than zero and at most `context_tokens`. |
| `tool_calling` | boolean | Defaults to `true` when not declared or inherited. A model with `tool_calling = false` is unsupported and never selectable. |
| `parallel_tool_calls` | boolean | Defaults to `true`; requires `tool_calling = true`. |
| `structured_output` | boolean | Defaults to `true`; declares JSON-structured output support. |
| `reasoning` | boolean | Reasoning support. |
| `temperature` | boolean | Temperature parameter support. |
| `top_p` | boolean | Top-p parameter support. |
| `seed` | boolean | Seed parameter support. |
| `compaction` | string | Optional; `"unsupported"` is the only accepted value and turns native compaction off. Omitted, a model on a Responses adaptor (or an `openai-compatible` adaptor with `request_endpoint = "responses"`) compacts natively, and Azure Responses does so with `model`, `version`, and `deployment_type` in `setup`. |
| `deferred_tools` | string | Optional `"native"` or `"unsupported"`; whether the model loads deferred tools. Omitted, the automatic rules under [provider fields](#provider-fields) decide: on an `anthropic` or `anthropic-compatible` adaptor a model is attempted (or `native` for a Claude model on `api.anthropic.com`), and every other custom model is unsupported. `"native"` on an adaptor that cannot load deferred tools is an error. |
| `reasoning_binding` | string | Optional `"prefix"` or `"none"`; whether the model binds replayed reasoning to its request prefix. Omitted, the automatic rules under [provider fields](#provider-fields) decide: a reasoning Claude model on an `anthropic`, `anthropic-compatible`, or Bedrock adaptor binds, and every other custom model does not. |
| `native_replay` | string | Optional `"unsupported"`, `"optional"`, or `"required"`; omission derives supported replay from the resolved adaptor and endpoint. |
| `media` | map | Per-kind (`image`, `audio`, `pdf`, `video`) input limits: nonempty `mime_types` string array, positive `max_bytes` and `max_count`. `max_count` is per request: when the history holds more parts of a kind, the oldest are replaced by a text placeholder in the outgoing request (see [media reads](../reference/tools.md#media-reads)). Exactly the non-text input modalities need entries; text-only models use `{}`. |

The three optimistic `true` defaults are declarations, not endpoint detection.
Set unsupported features to `false`. Invalid effective declarations are errors.
For an endpoint without parallel tool calls or structured output, add this
fragment to its capabilities table:

```toml
parallel_tool_calls = false
structured_output = false
```

cookie-agent requires tool calling. `tool_calling = false` (which also requires
`parallel_tool_calls = false`) is accepted, but the model compiles as
unsupported with the reason `no tool calling` and is never offered for
selection; a fallback chain skips it like any other unavailable model.

These flags neither request JSON for ordinary turns nor guarantee parallel
execution or backend support. Managed models retain explicit catalog false
declarations; only missing metadata falls back to true.

Input support also depends on the delivery channel. A modality accepted in a
user turn is not necessarily accepted in a tool result. Counts are enforced per
request; a tool result and its emitted messages share a combined budget.
See [media reads](../reference/tools.md#media-reads) for supported channels,
MIME types, retention, and operational limits. Unsupported combinations produce
tool errors, not generated media output.

### Replay and cancellation

Cancellation is derived as local-only; it does not guarantee server generation
or billing stops, and `capabilities.cancellation` is rejected.

All integrated SDK codecs support replay. Automatic replay is optional except
Anthropic reasoning, which requires native state. Azure ordinary replay does
not require deployment revision metadata; `model`, `version`, and
`deployment_type` remain required for native compaction, which Azure Responses
skips without them. Azure Chat supports
native text/tool replay, not provider-authoritative reasoning replay.
Explicit replay declarations remain authoritative and fail when incompatible;
`native_replay = "unsupported"` disables replay. Automatic replay is recomputed
for the effective variant endpoint.

Replay preserves assistant response history, not a prior HTTP request. With
replay enabled, the target prefers valid native blocks it supports:

| Content | Eligibility |
|---|---|
| Standard supported text, tools, and non-encrypted reasoning blocks | Portable across local models, variants, providers, endpoints, headers, and deployment fingerprints when the target supports their format and semantics |
| Encrypted/opaque reasoning: Responses `encrypted_content`, redacted Messages/Converse state, Gemini/Vertex `thoughtSignature` | Target format support and equal, known source/target effective wire model IDs are both required |
| Custom-adaptor-specific or unknown blocks/codecs | Only explicit target support authorizes replay; unknown formats are not guessed or translated |

Signed visible thinking is not encrypted reasoning. A supported Messages signed
thinking block can remain eligible across wire-model changes, but is not
automatically convertible to Responses reasoning. Native payload integrity and
agreement with normalized history are still validated; provider/header/model
fingerprints are not additional eligibility restrictions for standard blocks.
When a validated bundle can be separated safely, portable siblings survive
exclusion of an ineligible encrypted block.

Ordinary tool history can reconstruct from normalized text and calls if native
data is unavailable. Required continuation state cannot silently disappear:
missing, corrupt, or ineligible required reasoning/signatures fail closed, even
when ordinary siblings are portable. The exception is a known model switch:
when a turn's recorded source wire model differs from the target's, the
reasoning state the target cannot use is dropped and the turn is sent as
client-built history (Responses function calls and messages without their
provider item IDs), also in the middle of a tool loop. Anthropic thinking
blocks are passed back unchanged, as Anthropic documents for model switches. Saved evidence that opaque state was
required is distinct from an ordinary integrity marker; a tool call alone does
not imply encrypted state. Legacy history without that evidence is read
best-effort, not repaired by inventing missing native data. Missing source wire
identity never establishes equality for encrypted replay.

Switching providers can send eligible prior native state to the new endpoint.
Equal wire model IDs are necessary for encrypted replay, but a different service
can still reject ciphertext or signatures, even for that ID. A provider HTTP 400
is not automatically recovered by stripping reasoning and resending. Errors
follow the normal [retry and fallback policy](../engine/models.md#model_retry).
Replay neither enables prompt caching nor guarantees cache hits or live backend
acceptance. Cache policy and [native compaction](../sessions/compaction.md#native-provider-compaction)
retain their separate scope and validation rules: a compacted window serves
only its own provider and model, and other requests use the summary.

## Generation options

Model and variant `generation_options` supply shared generation settings. On a
custom base model, omission leaves optional values unset and `stop` empty; on
managed models and variants, supplied fields override individually. Agent limits
and explicit request settings can further constrain the effective request.

| Key | Type | Description |
|---|---|---|
| `temperature` | float | Finite value; requires `capabilities.temperature`. |
| `top_p` | float | Finite value; requires `capabilities.top_p`. |
| `max_output_tokens` | integer | Must be greater than zero and at most `capabilities.output_tokens`. Sent when the agent sets no output cap of its own; without it, requests send the full `output_tokens`. Catalog models have no default. |
| `stop` | array of strings | Stop sequences. |
| `seed` | integer | Requires `capabilities.seed`. |
| `tool_choice` | string or table | `"auto"`, `"none"`, `"required"`, or `{ named = "tool-name" }`; requires `capabilities.tool_calling`. |

Current integration limitation: authored `stop`, `seed`, and `tool_choice` are
accepted, validated, inherited, and recorded in run bindings, but the shared
request-default application does not forward them to SDK requests. Do not rely
on those authored fields to control a live request. Temperature, top-p,
maximum output tokens, and supported reasoning settings do reach request
construction; final behavior still depends on the selected adaptor and backend.

## Adaptor options

These are typed model/variant settings, not arbitrary JSON body fields. All are
optional; omission inherits before adaptor defaults apply. Explicit `false`
and empty lists remain overrides. Nonempty wrong-adaptor settings fail.

| Key | Type | Description |
|---|---|---|
| `request_endpoint` | string | `"completions"` (Chat Completions) or `"responses"`; selects the complete codec and route. |
| `beta` | array of strings | Anthropic beta header values; rejected for non-Anthropic adaptors. |
| `organization` | string | `OpenAI-Organization` header for OpenAI Chat (with or without auth) and authenticated OpenAI Responses; rejected for compatible and unauthenticated Responses. |
| `project` | string | `OpenAI-Project` header for OpenAI Chat (with or without auth) and authenticated OpenAI Responses; rejected for compatible and unauthenticated Responses. |
| `store` | boolean | OpenAI/compatible Responses only, not Azure. The stateless encoder supports `false`; `true` is rejected. |

### Request endpoint

| Adaptor | Omitted | `completions` | `responses` |
|---|---|---|---|
| `openai-chat` | Chat Completions | Supported | Supported |
| `openai-responses` | Responses | Supported | Supported |
| `openai-compatible` | Chat Completions | Supported | Compatible Responses |
| `azure-openai-chat` | Azure Chat | Supported | Supported |
| `azure-openai-responses` | Azure Responses | Supported | Supported |
| Anthropic, Gemini, Vertex Gemini, Bedrock Converse, Cohere | Native API | Rejected | Rejected |

Managed omission preserves catalog routing. Selection chooses the encoder,
decoder, streaming protocol, and route, not just a URL suffix. `completions`
means `/chat/completions`, not the legacy `/completions` API. Azure retains its
deployment-specific routing. Backend compatibility must be verified separately;
selecting Responses cannot add it to a server that only implements Chat.

Changing a variant endpoint validates all inherited settings against that
endpoint. For example, an inherited `store = false` conflicts with a Chat
variant; omit it on the base and put it only on the Responses variant instead.

## Variants and inheritance

Variant entries create absent IDs and sparsely update existing catalog variants.
Generation and adaptor fields inherit in order: catalog base, model overrides,
catalog variant, user variant. Omitted fields inherit, explicit `false` survives,
and lists replace (`[]` clears). Reasoning omission preserves the prior value;
a supplied tagged reasoning object replaces it as a whole. Headers merge by
normalized name, preserving empty-string deletion markers through composition.

Variants accept `display_name`, `model_id`, `generation_options`, `adaptor_options`,
`reasoning`, `headers`, and optional `enabled`. `enabled = false` removes an
existing variant or is a no-op for an absent ID; other fields alongside it are
errors. Existing positions are preserved, and new IDs append in sorted order.
An omitted or empty map preserves catalog variants. Named defaults must exist
and be enabled after composition. A new unnamed display label is derived from
its ID. Custom variants have no catalog layer, so editing shared base settings
changes every variant that does not override those fields.

`default_variant` selects a variant; it is not a generation setting. Omission
does not select the first authored variant. `"base"` explicitly selects the base;
named defaults are resolved after creation, overrides, and disabling.

Reasoning is optional and requires the model's reasoning capability. The tagged
object accepts exactly one of:

| Type | Fields | Constraints |
|---|---|---|
| `effort` | `value` | `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `default`; not Cohere |
| `toggle` | `enabled` boolean | Anthropic, Gemini, Vertex Gemini, Bedrock Converse, Cohere |
| `budget_tokens` | `value` signed integer | Same families as toggle; final adaptor validation determines supported budgets |

A concrete off toggle or `none` effort is not removal of the reasoning object.
There is no null/clear operation. Example fragment disabling a managed variant:

```toml
[providers.openai.models.gpt-5.variants.low]
enabled = false
```

### Provider definitions and headers

Providers are defined only in the user `config.toml`. The sparse rules above
apply inside one provider definition. Headers use the separate
[Request Header](../engine/models.md#headers) composition and ownership rules; their
values are public metadata, not secret-typed storage.

### Breaking configuration migration

Removed keys fail without aliases: `model_overrides` becomes `models`, model and
variant `defaults` becomes `generation_options`, and `options` becomes
`adaptor_options`. Replace `shape` and the ineffective `api_path` with
`adaptor_options.request_endpoint`. Remove authored `capabilities.cancellation`.
Replace variant `operation` directives with sparse entries or `enabled = false`.
Move top-level pricing to the model's [pricing table](#model-pricing).

## Prompt caching

Prompt-cache policy belongs to the provider definition. Omit `cache`, or a
field of it, to use the family defaults. A cache table is validated against
the provider's resolved adaptor; wrong-family fields and unknown keys are load
errors.

The following are fragments for already-defined providers, not a complete file:

```toml
[providers.anthropic.cache]
system = "1h"
tools = "1h"
rolling = "1h"

[providers."custom.bedrock".cache]
system = "5m"
tools = "5m"
rolling = "5m"

[providers.openai.cache]
mode = "auto"
ttl = "30m"
system = true
rolling = true

[providers."custom.compatible".cache]
prompt_cache_key = "tenant-${session_id}"
```

Here `custom.bedrock` is an existing custom `aws-bedrock-converse` provider.
A managed provider can contain models routed through different adaptor families;
a shared cache table must validate for its resolved models. In particular, do
not apply a Converse-only cache policy to a mixed Bedrock catalog provider that
also routes models through Responses. Use a custom provider for explicit
family-specific policy when the managed definition cannot share it.

Anthropic and Bedrock share three fields, `system`, `tools`, and `rolling`,
each `"1h"`, `"5m"`, or `"off"`. Their defaults depend on the layer of the
session the run belongs to:

| Session | `system` | `tools` | `rolling` |
|---|---|---|---|
| Root (no delegation parent) | `"1h"` | `"1h"` | `"1h"` |
| Subagent (a delegated child) | `"1h"` | `"1h"` | `"5m"` |

An authored
value applies to both layers: only the defaults differ. An agent's
[entry-level `cache`](agents.md#models) fills its unset fields from the same
layer defaults, and a subagent that inherits its parent's models inherits the
parent's entry-level `cache` with them. Internal agents (compaction, titles,
the approval reviewer) use the defaults of the layer of the run they serve;
compaction reuses that run's markers so it reads the cached prefix.

Marker order is tools, system, then rolling history, and a one-hour marker
cannot follow a five-minute marker. Authored values that break the order are a
load error. A default never does: an unset field after a five-minute marker
defaults to five minutes, so `tools = "5m"` alone gives five-minute system and
rolling markers too.

The one-hour TTL is generally available on the Anthropic API and needs no
`anthropic-beta` header, so `"1h"` placement, authored or default, sends only
the marker's `ttl`. Cookie agent never inserts an `anthropic-beta` value on the
user's behalf.

On Bedrock, only some models take a one-hour TTL: Claude Sonnet 4.5, Haiku
4.5, Opus 4.5, and later Claude models; older Claude models and other families
take five minutes only and may reject a `ttl`. Bedrock publishes no capability
for it, so Cookie agent reads it from the model ID: an
`anthropic.claude-<family>-<major>-<minor>` ID of version 4.5 or later, in any
region or profile prefix. On any other model, an application inference profile
ARN included, every default is `"5m"`. An authored `"1h"` is sent as written,
and an authored `"1h"` that would follow those five-minute defaults fails the
run's policy freeze with a cache-strategy error; author the earlier markers
too, or leave the field unset.

Setting all three Bedrock fields to `"off"` emits no cache points. Rolling
always marks the last non-system message. There is no `enabled` switch and no
indexed `messages` list. System and tool points are omitted from requests
without eligible system text or tools. The three structural placements stay
below Bedrock's four-point request limit.

Anthropic and Bedrock use structural markers. The selected policy is frozen for
the run, prior markers are cleared, and ordinary and compaction requests resolve
the same system, tools, and last-non-system placements. Compaction shares the
parent's cached prefix instead of creating an isolated cache namespace.

OpenAI and Azure OpenAI always send the session's bare UUIDv7 as
`prompt_cache_key`; this has no configuration field or opt-out. Their cache table
accepts `prompt_cache_retention`, `mode`, `ttl`, `system`, and `rolling`.
`prompt_cache_retention` is `"in_memory"` or `"24h"`, for models before GPT-5.6.
Setting `mode` or `ttl`, or setting `system` or `rolling` to true, enables
GPT-5.6 controls, which cannot be combined with `prompt_cache_retention`. Both
placements default to false; omitted `mode` and `ttl` then default to `"auto"`
and `"30m"`. `ttl` is `"30m"` or `"12h"`; `"12h"` requires the OpenAI Responses
API, and Chat Completions and Azure OpenAI reject it. `mode = "explicit"` disables the
provider-managed breakpoint, so `system = false` and `rolling = false` produce
zero cache writes. There is no tools placement.

Custom `openai-compatible` providers accept only `prompt_cache_key`. Omission
defaults to `${session_id}`, an empty string disables the key, and another value
is sent verbatim after `${session_id}` expansion. The expanded value must be at
most 64 characters. Other template variables are rejected.

Gemini caching is always implicit and has no configuration surface. A `cache`
table on Google Gemini or Vertex Gemini providers is an error. Cohere caching is
server-side automatic and likewise has no authored cache table.

Provider behavior changes independently of Cookie agent. See the official
[OpenAI prompt-caching guide](https://developers.openai.com/api/docs/guides/prompt-caching),
[Gemini context-caching guide](https://ai.google.dev/gemini-api/docs/generate-content/caching),
[Amazon Bedrock prompt-caching guide](https://docs.aws.amazon.com/bedrock/latest/userguide/prompt-caching.html),
[Cohere API reference](https://docs.cohere.com/v2/reference/chat), and
[Anthropic prompt-caching guide](https://docs.anthropic.com/en/docs/build-with-claude/prompt-caching)
for current model support, thresholds, retention, and billing.

### Breaking changes

1. The global `[prompt_caching]` table and all `[prompt_caching.<family>]` subtables are removed; use `[providers.<id>.cache]`.
2. Anthropic and Bedrock TTLs accept only `"1h"`, `"5m"`, and `"off"`. The former `"one_hour"` and `"five_minutes"` values are removed. Configuration is strict: any other TTL string (for example `"automatic"`, `"short"`, `"long"`, `"standard"`, `"none"`, or `"ephemeral"`) was never a cookie-agent literal and is a hard error, not an alias.
3. Google cache configuration is removed, including `mode` (`"implicit"`, `"explicit"`, or `"off"`) and `cached_content`; Gemini caching is always implicit.
4. Bedrock now uses only `system`, `tools`, and `rolling`. The `enabled` field, `messages` list, and each message entry's `history_index` and `ttl` fields are removed.
5. First-party OpenAI and Azure cache tables no longer accept `prompt_cache_key`; the bare session UUIDv7 is always sent. OpenAI-compatible providers own that field, default to `${session_id}`, and use `prompt_cache_key = ""` to disable it.
6. OpenAI cache `mode = "implicit"` is removed; use `mode = "auto"`. `mode = "explicit"` remains supported.

## Model pricing

Pricing overrides are empty by default. Managed models use prices from the
selected models.dev catalog. Add an entry for a custom model absent from the
catalog, or to override catalog prices with the provider terms that apply to
your account. Catalog context tiers are selected independently for each request
from its reported input-token count. Both managed and custom models use this
model-local table. Rates are validated even for disabled or unavailable models;
managed model IDs must still exist in the catalog.

```toml
[providers."custom.example".models."model-name".pricing]
input_per_million_usd = "1.25"
output_per_million_usd = "5.0"
```

All fields are optional quoted, finite, nonnegative decimal USD rates per
million tokens. Quoting preserves the authored decimal exactly.

Rates use fixed-point precision of 12 decimal places in USD per million tokens,
stored as an unsigned 128-bit scaled integer. Scientific notation is accepted
when exactly representable. Negative values, non-finite values, overflow, and
nonzero precision below that scale are rejected, not rounded. Pricing has no
variant override. The example above is a fragment for an existing model.

| Key | Applies to |
|---|---|
| `input_per_million_usd` | Input tokens not attributed to cache reads or writes |
| `output_per_million_usd` | Plain, non-reasoning output tokens |
| `reasoning_per_million_usd` | Reasoning output tokens; falls back to the output rate when omitted |
| `cache_read_per_million_usd` | Provider-reported cache-read input tokens |
| `cache_write_per_million_usd` | Provider-reported cache-write input tokens |

Precedence is config override, then catalog price, then no estimate. A config
entry replaces the catalog rate set for that model. When a selected rate set
does not distinguish cache reads or writes, those tokens use its plain input
rate; reasoning tokens similarly use its output rate when no reasoning rate is
present. An estimate is returned only when the selected source prices every
nonzero observed category and the provider reports every split needed by a
distinct rate. A session, agent, or global total is unpriced if any
model within it is unpriced. These are estimates from provider-reported token
counts, not invoices.
