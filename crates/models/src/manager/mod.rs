//! Atomic dynamic model runtime construction and provider-store orchestration.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex},
};

use arc_swap::ArcSwap;
use cookie_agent_identity::{
    AuthFieldName, AuthMethodId, AuthParameterId, CatalogRevision, ModelKey, ModelRevision,
    ModelSelection, ProtocolRecipeId, ProviderId, ProviderRecipeId, ProviderSetupRecipeId,
    ProviderStateRevision, RecipeCompilerVersion, RuntimeRevision, SetupFieldId,
};
use cookie_agent_protocol as protocol;
use oven_sdk::{
    AdapterId, CancellationCapability as OvenCancellation, Capability,
    CompactionCapability as OvenCompaction, LanguageModel, LanguageModelDescriptor,
    MediaCapabilities, MediaInputSupport, MediaSourceSupport, Modalities, Modality as OvenModality,
    ModelCapabilities as OvenCapabilities, ModelId, ModelIdentity, ModelLimits,
    ProviderId as OvenProviderId, ReplayCapability as OvenReplay, ReplayDeclaration, ReplayPolicy,
    Request,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use crate::{
    BoundedSetupString, ProviderDefinition, SafeSetupValue, SecretString, Sha256Digest,
    adapters::{
        AnthropicCacheStrategyConfig, AnthropicCacheTtlConfig, CacheStrategyConfig,
        GoogleCacheMode, OpenAiCacheMode, OpenAiPromptCacheRetention, OpenAiPromptCacheTtl,
        OvenAdapterFamily, oven::ModelBuildError,
    },
    authoring::{AuthOverride, ModelsDevProvider},
    catalog::CatalogSnapshot,
    compiler::{
        AuthSourceCategory, CompiledAuthShape, CompiledDynamicModel, CompiledModelStatus,
        DynamicCompileError, DynamicCompiler, ExecutableBehaviorInput,
        ExecutableCredentialMaterial, compile_executable, google_cached_content_parent,
        managed_provider_adapter, validate_managed_cache,
    },
    manifests::{
        CompiledSafeModelBlueprint, FrozenAuthParameterValue, FrozenCredentialBinding,
        FrozenCredentialSource, FrozenProviderSource, FrozenResolvedRequestDefaults,
        FrozenSetupBinding, FrozenVariantBlueprint, HeaderName, ModelSnapshotPayloadV1,
        NormalizedDecimal, SafeEndpointIdentity, SafeStaticHeaderValue, behavior_fingerprint,
        blueprint_fingerprint, canonical_state_fingerprint, selection_fingerprint,
    },
    provider_store::{
        ClientConnectId, ClientRequestId, ConnectMutation, ConnectProposal, DisconnectMutation,
        DisconnectProposal, DurableConnectionDescriptor, ProviderAuthValues,
        ProviderConnectionGeneration, ProviderStore, ProviderStoreError, ProviderStoreMutation,
        ProviderStoreSnapshot, SafePolicyString, StoredManagedConnection,
        StoredProviderPolicyProjection,
    },
    recipes::{
        COMPILER_VERSION, FamilyRecipe, FamilyRecipeRegistry, SetupRecipe, auth_method,
        family_registry, validate_setup,
    },
};

/// Exact credential category selected after authored/store/no-auth precedence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveCredentialSource {
    AuthoredApiKey,
    AuthoredOverride,
    ProviderStore,
    NoAuth,
    Unavailable,
}

/// Current catalog presence for one managed provider row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderPresence {
    Current,
    Removed,
}

/// Current Registry-1 verdict for a removed provider's retained store policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetainedFamilyMatch {
    SupportedRemoved,
    RemovedWithoutRetainedFamilyMatch,
}

impl RetainedFamilyMatch {
    #[must_use]
    pub const fn reason(self) -> Option<&'static str> {
        match self {
            Self::SupportedRemoved => None,
            Self::RemovedWithoutRetainedFamilyMatch => {
                Some("removed_without_retained_recipe_match")
            }
        }
    }
}

/// Safe current provider row, including configured providers removed from the catalog.
#[derive(Clone, Debug)]
pub struct CompiledProviderState {
    pub id: ProviderId,
    pub display_name: String,
    pub presence: ProviderPresence,
    pub support_reason: Option<String>,
    pub retained_family_match: Option<RetainedFamilyMatch>,
    pub authored: bool,
    pub stored: bool,
    pub effective_auth: EffectiveCredentialSource,
    pub durable_connection: Option<DurableConnectionDescriptor>,
    /// Catalog model rows that compiled to no model, sorted by ID, with the
    /// quarantine or compiler reason. Compiled-but-unavailable models (setup
    /// or credentials missing) live in the runtime model map instead.
    pub unsupported_models: Vec<crate::compiler::UnsupportedModel>,
}

/// What stays of a compiled model nothing can run yet, for want of setup or
/// credentials: nearly all of a catalog's thousands, whose full compile would
/// sit unused. Connecting its provider compiles it again.
#[derive(Clone, Debug)]
pub struct UnavailableModel {
    pub key: ModelKey,
    pub display_name: String,
    pub status: CompiledModelStatus,
    pub variants: Vec<cookie_agent_identity::VariantId>,
    behavior_fingerprint: Sha256Digest,
    credential_source: EffectiveCredentialSource,
    setup_fingerprint: Sha256Digest,
    config_override_fingerprint: Sha256Digest,
}

impl UnavailableModel {
    fn of(model: &CompiledRuntimeModel) -> Self {
        Self {
            key: model.key.clone(),
            display_name: model.model.display_name.clone(),
            status: model.model.status,
            variants: model.model.variants.keys().cloned().collect(),
            behavior_fingerprint: model.model.behavior_fingerprint.clone(),
            credential_source: model.credential_source,
            setup_fingerprint: model.setup_fingerprint.clone(),
            config_override_fingerprint: model.config_override_fingerprint.clone(),
        }
    }
}

/// One complete compiled model plus its exact safe source and credential bindings.
#[derive(Clone)]
pub struct CompiledRuntimeModel {
    pub key: ModelKey,
    pub model: CompiledDynamicModel,
    pub source: RuntimeProviderSource,
    pub config_override_fingerprint: Sha256Digest,
    pub setup_values: BTreeMap<SetupFieldId, SafeSetupValue>,
    pub setup_fingerprint: Sha256Digest,
    pub setup_recipe: ProviderSetupRecipeId,
    pub credential_source: EffectiveCredentialSource,
    pub static_headers: crate::compiler::SharedHeaders,
    executable: Option<ExecutableBehavior>,
    variant_executables: BTreeMap<cookie_agent_identity::VariantId, ExecutableBehavior>,
}

#[derive(Clone)]
struct ExecutableBehavior {
    adapter: OvenAdapterFamily,
    model: Arc<dyn LanguageModel>,
    defaults: crate::ResolvedRequestDefaults,
    provider_options: oven_sdk::ProviderOptions,
    behavior_fingerprint: Sha256Digest,
    /// Resource parent that qualifies an explicit Google cache name for this wire.
    cached_content_parent: Option<String>,
    /// Requests ask OpenAI Responses for server-side compaction in the stream.
    compacts_in_stream: bool,
}

/// Exact executable model behavior retained by one runtime publication.
#[derive(Clone)]
pub struct ResolvedExecutableModel {
    selection: ModelSelection,
    model: Arc<dyn LanguageModel>,
    defaults: crate::ResolvedRequestDefaults,
    provider_options: oven_sdk::ProviderOptions,
    behavior_fingerprint: Sha256Digest,
    adapter: OvenAdapterFamily,
    cached_content_parent: Option<String>,
    compacts_in_stream: bool,
}

impl ResolvedExecutableModel {
    /// Whether the server compacts this model's context inside its requests,
    /// given a threshold with [`Self::with_compact_threshold`].
    #[must_use]
    pub const fn compacts_in_stream(&self) -> bool {
        self.compacts_in_stream
    }

    /// Asks the server to compact once the request's rendered input passes
    /// `threshold` tokens. Models that do not compact in the stream ignore it.
    #[must_use]
    pub fn with_compact_threshold(&self, request: Request, threshold: u64) -> Request {
        if !self.compacts_in_stream || threshold == 0 {
            return request;
        }
        with_responses_option(request, "compact_threshold", threshold.into())
    }

    /// Keeps the first `turns` history turns in place when the request
    /// starts at the latest server-side compaction item, which stands for
    /// everything else before it. Models that do not compact in the stream
    /// ignore it.
    #[must_use]
    pub fn with_compaction_kept_turns(&self, request: Request, turns: usize) -> Request {
        if !self.compacts_in_stream || turns == 0 {
            return request;
        }
        with_responses_option(request, "compaction_kept_turns", turns.into())
    }

    #[must_use]
    pub fn selection(&self) -> &ModelSelection {
        &self.selection
    }

    #[must_use]
    pub fn model(&self) -> &Arc<dyn LanguageModel> {
        &self.model
    }

    #[must_use]
    pub fn behavior_fingerprint(&self) -> &Sha256Digest {
        &self.behavior_fingerprint
    }

    #[must_use]
    pub const fn adapter_family(&self) -> OvenAdapterFamily {
        self.adapter
    }

    #[must_use]
    pub fn prepare_request(&self, request: Request) -> Request {
        self.prepare_request_inner(request, None)
    }

    #[must_use]
    pub fn prepare_request_with_cache_strategy(
        &self,
        request: Request,
        strategy: Option<&CacheStrategyConfig>,
    ) -> Request {
        self.prepare_request_inner(request, Some(strategy))
    }

    /// Applies model defaults while deferring prompt-cache placement until interception completes.
    #[must_use]
    pub fn prepare_request_before_cache_strategy(
        &self,
        request: Request,
        strategy: Option<&CacheStrategyConfig>,
    ) -> Request {
        self.prepare_request_defaults(request, Some(strategy)).0
    }

    /// Applies prompt-cache placement once to an authoritative intercepted request.
    #[must_use]
    pub fn apply_prompt_cache_strategy(
        &self,
        mut request: Request,
        strategy: Option<&CacheStrategyConfig>,
    ) -> Request {
        if let Some(strategy) = strategy {
            apply_cache_strategy(
                &mut request,
                self.adapter,
                self.cached_content_parent.as_deref(),
                strategy,
            );
        }
        request
    }

    fn prepare_request_inner(
        &self,
        request: Request,
        strategy_override: Option<Option<&CacheStrategyConfig>>,
    ) -> Request {
        let (mut request, strategy) = self.prepare_request_defaults(request, strategy_override);
        if (self
            .model
            .capabilities()
            .features
            .contains(Capability::PROMPT_CACHING)
            || matches!(
                self.adapter,
                OvenAdapterFamily::OpenaiChat
                    | OvenAdapterFamily::OpenaiResponses
                    | OvenAdapterFamily::OpenaiCompatible
                    | OvenAdapterFamily::AzureOpenaiChat
                    | OvenAdapterFamily::AzureOpenaiResponses
            ))
            && let Some(strategy) = strategy.as_ref()
        {
            apply_cache_strategy(
                &mut request,
                self.adapter,
                self.cached_content_parent.as_deref(),
                strategy,
            );
        }
        request
    }

    fn prepare_request_defaults(
        &self,
        request: Request,
        strategy_override: Option<Option<&CacheStrategyConfig>>,
    ) -> (Request, Option<CacheStrategyConfig>) {
        let mut request = self.defaults.apply(self.adapter, request);
        request
            .provider_options
            .extend(self.provider_options.clone());
        fit_visible_output_to_thinking_budget(
            &mut request,
            self.model.capabilities().limits.output,
        );
        let strategy = strategy_override.flatten().cloned();
        (request, strategy)
    }
}

/// Bounds visible output so output plus a manual thinking budget stays within the model's output
/// limit.
///
/// Requests default to the model's full output limit. Anthropic Messages treats
/// `max_output_tokens` as visible output and sends `max_tokens = max_output_tokens +
/// budget_tokens`, rejecting totals above the output limit, so every manual budget would fail.
/// The budget is read from the resolved request's Anthropic options, which every
/// Anthropic-protocol adapter (first-party, compatible, Vertex, AWS) shares; wires that count
/// thinking inside the output limit (Bedrock Converse, Gemini) carry no such budget and are
/// unaffected. An explicit smaller cap is kept.
fn fit_visible_output_to_thinking_budget(request: &mut Request, output_limit: Option<u64>) {
    let (Some(limit), Some(requested)) = (output_limit, request.inference.max_output_tokens) else {
        return;
    };
    let budget = request
        .provider_options
        .get("anthropic")
        .and_then(|options| {
            serde_json::from_value::<oven_sdk_anthropic::AnthropicRequestOptions>(options.clone())
                .ok()
        })
        .and_then(|options| match options.thinking {
            Some(oven_sdk_anthropic::AnthropicThinking::Enabled { budget_tokens, .. }) => {
                Some(budget_tokens)
            }
            _ => None,
        });
    if let Some(budget) = budget {
        request.inference.max_output_tokens =
            Some(requested.min(limit.saturating_sub(budget)).max(1));
    }
}

/// Places one prompt-cache strategy into the request's provider options.
///
/// `cached_content_parent` qualifies an explicit Google cache name: the Gemini
/// API takes `cachedContents/{id}` as is, while Vertex AI requires the full
/// `projects/{project}/locations/{location}/cachedContents/{id}` resource.
fn apply_cache_strategy(
    request: &mut Request,
    adapter: OvenAdapterFamily,
    cached_content_parent: Option<&str>,
    strategy: &CacheStrategyConfig,
) {
    match (adapter, strategy) {
        (
            OvenAdapterFamily::Anthropic | OvenAdapterFamily::AnthropicCompatible,
            CacheStrategyConfig::Anthropic(strategy),
        ) => apply_anthropic_cache_strategy(request, strategy),
        (OvenAdapterFamily::AwsBedrockConverse, CacheStrategyConfig::Bedrock(strategy)) => {
            let mut strategy = strategy.clone();
            if request.tools.is_empty() {
                strategy.tools = None;
            }
            if !request.history.iter().any(|turn| {
                matches!(
                    turn,
                    oven_sdk::HistoryTurn::System(message)
                        if message.content.iter().any(|part| {
                            matches!(part, oven_sdk::SystemPart::Text(text) if !text.text.is_empty())
                        })
                )
            }) {
                strategy.system = None;
            }
            let last_message = last_non_system_history_index(&request.history);
            strategy.messages.retain_mut(|point| {
                if point.history_index != usize::MAX {
                    return true;
                }
                if let Some(index) = last_message {
                    point.history_index = index;
                    true
                } else {
                    false
                }
            });
            set_option(
                &mut request.provider_options,
                "bedrock",
                None,
                "cache",
                Some(serde_json::to_value(strategy).expect("Bedrock cache strategy serializes")),
            );
        }
        (
            OvenAdapterFamily::GoogleGemini | OvenAdapterFamily::GoogleVertexGemini,
            CacheStrategyConfig::Google(strategy),
        ) => {
            let namespace = if adapter == OvenAdapterFamily::GoogleGemini {
                "google"
            } else {
                "google_vertex"
            };
            // Oven's Google option structs are camelCase: `cachedContent`
            // becomes the top-level generateContent `cachedContent` field.
            match strategy.mode {
                GoogleCacheMode::Implicit => {}
                GoogleCacheMode::Off => set_option(
                    &mut request.provider_options,
                    namespace,
                    None,
                    "cachedContent",
                    None,
                ),
                GoogleCacheMode::Explicit => set_option(
                    &mut request.provider_options,
                    namespace,
                    None,
                    "cachedContent",
                    strategy.cached_content.as_ref().map(|name| {
                        Value::String(match cached_content_parent {
                            Some(parent) => format!("{parent}/{name}"),
                            None => name.clone(),
                        })
                    }),
                ),
            }
        }
        (
            OvenAdapterFamily::OpenaiChat
            | OvenAdapterFamily::OpenaiResponses
            | OvenAdapterFamily::OpenaiCompatible
            | OvenAdapterFamily::AzureOpenaiChat
            | OvenAdapterFamily::AzureOpenaiResponses,
            CacheStrategyConfig::OpenAi(strategy),
        ) => {
            let (namespace, section) = match adapter {
                OvenAdapterFamily::OpenaiChat => ("openai", "chat"),
                OvenAdapterFamily::OpenaiResponses => ("openai", "responses"),
                OvenAdapterFamily::OpenaiCompatible => ("openai", "chat"),
                OvenAdapterFamily::AzureOpenaiChat => ("azure_openai", "chat"),
                OvenAdapterFamily::AzureOpenaiResponses => ("azure_openai", "responses"),
                _ => unreachable!("OpenAI family match checked"),
            };
            set_option(
                &mut request.provider_options,
                namespace,
                Some(section),
                "prompt_cache_key",
                strategy.prompt_cache_key.clone().map(Value::String),
            );
            set_option(
                &mut request.provider_options,
                namespace,
                Some(section),
                "prompt_cache_retention",
                strategy.prompt_cache_retention.map(|retention| {
                    Value::String(
                        match retention {
                            OpenAiPromptCacheRetention::InMemory => "in_memory",
                            OpenAiPromptCacheRetention::TwentyFourHours => "24h",
                        }
                        .into(),
                    )
                }),
            );
            set_option(
                &mut request.provider_options,
                namespace,
                Some(section),
                "prompt_cache_options",
                openai_prompt_cache_options(adapter, strategy),
            );
            apply_openai_cache_breakpoints(request, adapter, strategy);
        }
        _ => {}
    }
}

fn openai_prompt_cache_options(
    adapter: OvenAdapterFamily,
    strategy: &crate::adapters::OpenAiCacheStrategyConfig,
) -> Option<Value> {
    let (Some(mode), Some(ttl)) = (strategy.mode, strategy.ttl) else {
        return None;
    };
    Some(match adapter {
        OvenAdapterFamily::OpenaiChat | OvenAdapterFamily::OpenaiResponses => {
            serde_json::to_value(oven_sdk_openai::OpenAiPromptCacheOptions {
                mode: Some(match mode {
                    OpenAiCacheMode::Implicit => oven_sdk_openai::OpenAiPromptCacheMode::Implicit,
                    OpenAiCacheMode::Explicit => oven_sdk_openai::OpenAiPromptCacheMode::Explicit,
                }),
                ttl: Some(match ttl {
                    OpenAiPromptCacheTtl::ThirtyMinutes => {
                        oven_sdk_openai::OpenAiPromptCacheTtl::ThirtyMinutes
                    }
                    OpenAiPromptCacheTtl::TwelveHours => {
                        oven_sdk_openai::OpenAiPromptCacheTtl::TwelveHours
                    }
                }),
                prewarm: None,
            })
            .expect("OpenAI cache options serialize")
        }
        OvenAdapterFamily::AzureOpenaiChat | OvenAdapterFamily::AzureOpenaiResponses => {
            let mode = match mode {
                OpenAiCacheMode::Implicit => oven_sdk_azure::AzureOpenAiPromptCacheMode::Implicit,
                OpenAiCacheMode::Explicit => oven_sdk_azure::AzureOpenAiPromptCacheMode::Explicit,
            };
            match ttl {
                OpenAiPromptCacheTtl::ThirtyMinutes => {
                    serde_json::to_value(oven_sdk_azure::AzureOpenAiPromptCacheOptions {
                        mode: Some(mode),
                        ttl: Some(oven_sdk_azure::AzureOpenAiPromptCacheTtl::ThirtyMinutes),
                    })
                    .expect("Azure OpenAI cache options serialize")
                }
                // Config validation rejects 12h for Azure. Should one reach
                // here anyway, Oven's strict option decoding refuses the
                // request before any provider I/O instead of sending 30m.
                OpenAiPromptCacheTtl::TwelveHours => serde_json::json!({
                    "mode": mode,
                    "ttl": "12h",
                }),
            }
        }
        _ => return None,
    })
}

fn apply_openai_cache_breakpoints(
    request: &mut Request,
    adapter: OvenAdapterFamily,
    strategy: &crate::adapters::OpenAiCacheStrategyConfig,
) {
    if strategy.system
        && let Some(oven_sdk::HistoryTurn::System(message)) = request.history.first_mut()
        && let Some(text) = message
            .content
            .iter_mut()
            .rev()
            .find_map(|part| match part {
                oven_sdk::SystemPart::Text(text) if !text.text.is_empty() => Some(text),
                oven_sdk::SystemPart::Text(_) | oven_sdk::SystemPart::Custom(_) => None,
            })
    {
        mark_openai_cache_breakpoint(text, adapter);
    }
    if strategy.rolling
        && let Some(index) = request.history.iter().rposition(|turn| {
            matches!(turn, oven_sdk::HistoryTurn::User(message) if message.content.iter().any(
                |part| matches!(part, oven_sdk::InputPart::Text(text) if !text.text.is_empty())
            ))
        })
        && let oven_sdk::HistoryTurn::User(message) = &mut request.history[index]
        && let Some(text) = message
            .content
            .iter_mut()
            .rev()
            .find_map(|part| match part {
                oven_sdk::InputPart::Text(text) if !text.text.is_empty() => Some(text),
                oven_sdk::InputPart::Text(_)
                | oven_sdk::InputPart::File(_)
                | oven_sdk::InputPart::Custom(_) => None,
            })
    {
        mark_openai_cache_breakpoint(text, adapter);
    }
}

fn mark_openai_cache_breakpoint(text: &mut oven_sdk::TextPart, adapter: OvenAdapterFamily) {
    *text = match adapter {
        OvenAdapterFamily::OpenaiChat | OvenAdapterFamily::OpenaiResponses => {
            oven_sdk_openai::OpenAiPromptCacheBreakpointExt::with_openai_prompt_cache_breakpoint(
                text.clone(),
            )
        }
        OvenAdapterFamily::AzureOpenaiChat | OvenAdapterFamily::AzureOpenaiResponses => {
            oven_sdk_azure::AzureOpenAiPromptCacheBreakpointExt::with_azure_openai_prompt_cache_breakpoint(
                text.clone(),
            )
        }
        _ => return,
    };
}

fn set_option(
    options: &mut oven_sdk::ProviderOptions,
    namespace: &str,
    section: Option<&str>,
    key: &str,
    value: Option<Value>,
) {
    let namespace = options
        .entry(namespace.into())
        .or_insert_with(|| Value::Object(Default::default()));
    let Value::Object(namespace) = namespace else {
        return;
    };
    let target = if let Some(section) = section {
        let section = namespace
            .entry(section)
            .or_insert_with(|| Value::Object(Default::default()));
        let Value::Object(section) = section else {
            return;
        };
        section
    } else {
        namespace
    };
    if let Some(value) = value {
        target.insert(key.into(), value);
    } else {
        target.remove(key);
    }
}

fn clear_message_cache(options: &mut oven_sdk::ProviderOptions) {
    if let Some(Value::Object(anthropic)) = options.get_mut("anthropic") {
        anthropic.remove("cache_control");
    }
}

fn set_message_cache(options: &mut oven_sdk::ProviderOptions, ttl: AnthropicCacheTtlConfig) {
    let anthropic = options
        .entry("anthropic".into())
        .or_insert_with(|| Value::Object(Default::default()));
    if let Value::Object(anthropic) = anthropic {
        anthropic.insert("cache_control".into(), json!({ "ttl": ttl }));
    }
}

fn apply_anthropic_cache_strategy(request: &mut Request, strategy: &AnthropicCacheStrategyConfig) {
    for tool in &mut request.tools {
        clear_message_cache(&mut tool.provider_options);
    }
    for turn in &mut request.history {
        clear_message_cache(turn_provider_options_mut(turn));
    }

    let system_index = request.history.first().and_then(|turn| match turn {
        oven_sdk::HistoryTurn::System(message) if system_message_is_eligible(message) => Some(0),
        _ => None,
    });
    if let (Some(index), Some(ttl)) = (system_index, strategy.system) {
        set_message_cache(turn_provider_options_mut(&mut request.history[index]), ttl);
    }

    if !request.tools.is_empty()
        && !matches!(request.tool_choice, oven_sdk::ToolChoice::None)
        && let Some(ttl) = strategy.tools
        && let Some(tool) = request.tools.last_mut()
    {
        set_message_cache(&mut tool.provider_options, ttl);
    }

    if let Some(ttl) = strategy.rolling
        && let Some(index) = last_non_system_history_index(&request.history)
        && Some(index) != system_index
    {
        set_message_cache(turn_provider_options_mut(&mut request.history[index]), ttl);
    }
}

fn turn_provider_options_mut(turn: &mut oven_sdk::HistoryTurn) -> &mut oven_sdk::ProviderOptions {
    match turn {
        oven_sdk::HistoryTurn::System(message) => &mut message.provider_options,
        oven_sdk::HistoryTurn::User(message) => &mut message.provider_options,
        oven_sdk::HistoryTurn::Assistant(turn) => &mut turn.message.provider_options,
        oven_sdk::HistoryTurn::Tool(message) => &mut message.provider_options,
    }
}

fn system_message_is_eligible(message: &oven_sdk::SystemMessage) -> bool {
    message
        .content
        .iter()
        .any(|part| matches!(part, oven_sdk::SystemPart::Text(text) if !text.text.is_empty()))
}

fn last_non_system_history_index(history: &[oven_sdk::HistoryTurn]) -> Option<usize> {
    history
        .iter()
        .rposition(|turn| !matches!(turn, oven_sdk::HistoryTurn::System(_)))
}

impl fmt::Debug for ResolvedExecutableModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedExecutableModel")
            .field("selection", &self.selection)
            .field("behavior_fingerprint", &self.behavior_fingerprint)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for CompiledRuntimeModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompiledRuntimeModel")
            .field("key", &self.key)
            .field("model", &self.model)
            .field("source", &self.source)
            .field(
                "config_override_fingerprint",
                &self.config_override_fingerprint,
            )
            .field("setup_values", &self.setup_values)
            .field("setup_fingerprint", &self.setup_fingerprint)
            .field("setup_recipe", &self.setup_recipe)
            .field("credential_source", &self.credential_source)
            .field("static_headers", &self.static_headers)
            .field("executable", &self.executable.is_some())
            .field(
                "variant_executables",
                &self.variant_executables.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[derive(Clone, Debug)]
pub enum RuntimeProviderSource {
    Managed {
        family_id: ProviderRecipeId,
        source_record_digest: Sha256Digest,
        recipe_fingerprint: Sha256Digest,
        package_claim: String,
    },
    Custom {
        safe_definition_fingerprint: Sha256Digest,
    },
}

/// Immutable complete model runtime used by all manager mutations.
#[derive(Clone)]
pub struct CompiledModelRuntime {
    authored: Arc<BTreeMap<ProviderId, ProviderDefinition>>,
    global_headers: Arc<BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>>,
    catalog: Arc<CatalogSnapshot>,
    store: ProviderStoreSnapshot,
    recipe_registry_revision: cookie_agent_identity::RecipeRegistryRevision,
    model_revision: ModelRevision,
    runtime_revision: RuntimeRevision,
    providers: Arc<Vec<CompiledProviderState>>,
    /// The models that can run.
    models: Arc<BTreeMap<ModelKey, Arc<CompiledRuntimeModel>>>,
    unavailable: Arc<BTreeMap<ModelKey, Arc<UnavailableModel>>>,
    /// Each catalog-backed provider's compiled output, kept so the next
    /// compile can reuse a provider whose inputs did not change.
    managed: Arc<BTreeMap<ProviderId, Arc<CompiledManagedProvider>>>,
    /// The built-in ChatGPT provider's signed-in account when it was compiled.
    chatgpt_account: Option<crate::chatgpt::AccountSummary>,
}

/// One catalog-backed provider's compiled row and models. It is a pure
/// function of the catalog revision and entry, the provider's authored
/// definition and stored connection, and the global headers.
struct CompiledManagedProvider {
    state: CompiledProviderState,
    models: Vec<Arc<CompiledRuntimeModel>>,
    unavailable: Vec<Arc<UnavailableModel>>,
}

impl CompiledModelRuntime {
    #[must_use]
    pub fn authored(&self) -> &BTreeMap<ProviderId, ProviderDefinition> {
        &self.authored
    }

    #[must_use]
    pub fn catalog(&self) -> &Arc<CatalogSnapshot> {
        &self.catalog
    }

    #[must_use]
    pub fn store(&self) -> &ProviderStoreSnapshot {
        &self.store
    }

    #[must_use]
    pub fn provider_state_revision(&self) -> ProviderStateRevision {
        self.store.provider_state_revision()
    }

    #[must_use]
    pub fn model_revision(&self) -> &ModelRevision {
        &self.model_revision
    }

    #[must_use]
    pub fn runtime_revision(&self) -> &RuntimeRevision {
        &self.runtime_revision
    }

    /// Where a transcription through `provider_id` goes: the provider's API
    /// URL and the credentials its models use, chosen as for them (authored
    /// `api_key` or `auth_override`, else the stored connection, else no
    /// auth for a local server), with the global, provider, and `headers`
    /// headers.
    /// Whether the provider offers `/audio/transcriptions` is not known
    /// here; the request tells (`docs/site/specs/voice-input.md` 5.2).
    pub fn transcription_target(
        &self,
        provider_id: &ProviderId,
        headers: &BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>,
    ) -> Result<crate::transcription::TranscriptionTarget, crate::transcription::TranscriptionError>
    {
        use crate::transcription::{TranscriptionError, TranscriptionTarget};
        let not_configured = || TranscriptionError::NotConfigured(provider_id.to_string());
        if let Some(ProviderDefinition::Custom(custom)) = self.authored.get(provider_id) {
            let header_name = custom
                .auth
                .parameters
                .iter()
                .find(|(id, _)| id.as_str() == "header_name")
                .map(|(_, value)| value.as_str().to_owned());
            let material = ExecutableCredentialMaterial {
                method: custom.auth.method.as_str().to_owned(),
                values: custom
                    .auth
                    .values
                    .iter()
                    .map(|(field, value)| (field.clone(), value.expose().to_owned()))
                    .collect(),
                token_source: None,
            };
            return TranscriptionTarget::from_parts(
                custom.endpoint.as_str(),
                &material,
                header_name.as_deref(),
                &self.global_headers,
                &[&custom.headers, headers],
            );
        }
        let authored = self
            .authored
            .get(provider_id)
            .and_then(ProviderDefinition::managed);
        let record = self
            .catalog
            .provider(provider_id)
            .and_then(|entry| entry.record.as_ref())
            .ok_or_else(not_configured)?;
        let recipe = family_registry()
            .classify(record)
            .ok_or_else(not_configured)?;
        let stored = self.store.provider(provider_id);
        let effective = effective_managed(provider_id, record, recipe, authored, stored)
            .map_err(|_| not_configured())?;
        if effective.credential_source == EffectiveCredentialSource::Unavailable {
            return Err(TranscriptionError::NoCredentials(provider_id.to_string()));
        }
        let base = match authored.and_then(|provider| provider.base_url.as_ref()) {
            Some(url) => url.as_str().to_owned(),
            None => resolved_provider_endpoint(record, recipe, &effective.setup_values)
                .map_err(|_| not_configured())?,
        };
        TranscriptionTarget::from_parts(
            &base,
            &effective.credentials,
            None,
            &self.global_headers,
            &[&effective.provider.headers, headers],
        )
    }

    /// The built-in ChatGPT provider's signed-in account.
    #[must_use]
    pub fn chatgpt_account(&self) -> Option<&crate::chatgpt::AccountSummary> {
        self.chatgpt_account.as_ref()
    }

    #[must_use]
    pub fn providers(&self) -> &[CompiledProviderState] {
        &self.providers
    }

    #[must_use]
    pub fn models(&self) -> &BTreeMap<ModelKey, Arc<CompiledRuntimeModel>> {
        &self.models
    }

    #[must_use]
    pub fn model(&self, key: &ModelKey) -> Option<&CompiledRuntimeModel> {
        self.models.get(key).map(AsRef::as_ref)
    }

    /// The models that want setup or credentials before they can run.
    #[must_use]
    pub fn unavailable_models(&self) -> &BTreeMap<ModelKey, Arc<UnavailableModel>> {
        &self.unavailable
    }

    /// Whether `key` is a compiled model, able to run or not, and which.
    #[must_use]
    pub fn model_status(&self, key: &ModelKey) -> Option<CompiledModelStatus> {
        self.models
            .get(key)
            .map(|model| model.model.status)
            .or_else(|| self.unavailable.get(key).map(|model| model.status))
    }

    /// Whether `key` is a compiled model, able to run or not, with `variant`.
    #[must_use]
    pub fn model_has_variant(
        &self,
        key: &ModelKey,
        variant: &cookie_agent_identity::VariantId,
    ) -> bool {
        self.models
            .get(key)
            .map(|model| model.model.variants.contains_key(variant))
            .or_else(|| {
                self.unavailable
                    .get(key)
                    .map(|model| model.variants.contains(variant))
            })
            .unwrap_or(false)
    }

    pub fn resolve(
        &self,
        selection: &ModelSelection,
    ) -> Result<ResolvedExecutableModel, ModelManagerError> {
        self.models
            .get(&selection.model)
            .ok_or_else(|| ModelManagerError::UnknownModel(selection.model.clone()))?
            .resolve(selection)
    }

    /// Allocates the secret-free schema-1 payload that run bindings are frozen against.
    pub fn manifest_payload(&self) -> Result<ModelSnapshotPayloadV1, ModelManagerError> {
        let mut blueprints = self
            .models
            .values()
            .filter(|model| model.model.status == CompiledModelStatus::Available)
            .map(|model| model.blueprint())
            .collect::<Result<Vec<_>, _>>()?;
        blueprints.sort_by(|left, right| left.selection.model.cmp(&right.selection.model));
        Ok(ModelSnapshotPayloadV1 {
            catalog_revision: self.catalog.revision.clone(),
            recipe_registry_revision: self.recipe_registry_revision.clone(),
            provider_state_revision: self.store.provider_state_revision(),
            model_revision: self.model_revision.clone(),
            blueprints,
        })
    }
}

impl fmt::Debug for CompiledModelRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompiledModelRuntime")
            .field("catalog_revision", &self.catalog.revision)
            .field("provider_state_revision", &self.provider_state_revision())
            .field("model_revision", &self.model_revision)
            .field("runtime_revision", &self.runtime_revision)
            .field("providers", &self.providers.len())
            .field("models", &self.models.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl CompiledRuntimeModel {
    pub fn resolve(
        &self,
        selection: &ModelSelection,
    ) -> Result<ResolvedExecutableModel, ModelManagerError> {
        if selection.model != self.key {
            return Err(ModelManagerError::UnknownModel(selection.model.clone()));
        }
        let behavior = match selection.variant.as_ref() {
            Some(variant) => self
                .variant_executables
                .get(variant)
                .ok_or_else(|| ModelManagerError::UnknownVariant(selection.clone()))?,
            None => self
                .executable
                .as_ref()
                .ok_or_else(|| ModelManagerError::ModelUnavailable(self.key.clone()))?,
        };
        Ok(ResolvedExecutableModel {
            selection: selection.clone(),
            adapter: behavior.adapter,
            model: Arc::clone(&behavior.model),
            defaults: behavior.defaults.clone(),
            provider_options: behavior.provider_options.clone(),
            behavior_fingerprint: behavior.behavior_fingerprint.clone(),
            cached_content_parent: behavior.cached_content_parent.clone(),
            compacts_in_stream: behavior.compacts_in_stream,
        })
    }

    fn blueprint(&self) -> Result<CompiledSafeModelBlueprint, ModelManagerError> {
        let provider_id = self.key.provider_id();
        let source = match &self.source {
            RuntimeProviderSource::Managed {
                family_id,
                source_record_digest,
                recipe_fingerprint,
                package_claim,
            } => FrozenProviderSource::Managed {
                provider_recipe: family_id.clone(),
                source_record_digest: protocol_digest(source_record_digest),
                recipe_fingerprint: protocol_digest(recipe_fingerprint),
                package_claim: package_claim.clone(),
            },
            RuntimeProviderSource::Custom {
                safe_definition_fingerprint,
            } => FrozenProviderSource::Custom {
                safe_definition_fingerprint: protocol_digest(safe_definition_fingerprint),
            },
        };
        let credential_source = match self.credential_source {
            EffectiveCredentialSource::AuthoredApiKey => FrozenCredentialSource::AuthoredApiKey,
            EffectiveCredentialSource::AuthoredOverride => FrozenCredentialSource::AuthoredOverride,
            EffectiveCredentialSource::ProviderStore => FrozenCredentialSource::ProviderStore,
            EffectiveCredentialSource::NoAuth => FrozenCredentialSource::NoAuth,
            EffectiveCredentialSource::Unavailable => {
                return Err(ModelManagerError::RuntimeCompileFailed);
            }
        };
        let setup_values = protocol_setup_values(&self.setup_values)?;
        let defaults = frozen_defaults(&crate::ResolvedRequestDefaults {
            request: self.model.defaults.clone(),
            reasoning: None,
        })?;
        let options = protocol_options(&self.model, &self.setup_values)?;
        let descriptor = safe_descriptor(&provider_id, &self.model)?;
        let mut variants = self
            .model
            .variants
            .iter()
            .map(|(id, variant)| {
                let selected = self
                    .model
                    .selected(&variant.options, variant.model_id.as_ref())?;
                Ok(FrozenVariantBlueprint {
                    id: id.clone(),
                    descriptor: safe_descriptor(&provider_id, &selected)?,
                    defaults: frozen_defaults(&crate::ResolvedRequestDefaults {
                        request: variant.defaults.clone(),
                        reasoning: variant.reasoning.clone(),
                    })?,
                    options: { protocol_options(&selected, &self.setup_values)? },
                    static_headers: variant
                        .headers
                        .iter()
                        .map(|(name, value)| {
                            Ok((
                                HeaderName::new(name.as_str())
                                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                                SafeStaticHeaderValue::new(value.as_str())
                                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                            ))
                        })
                        .collect::<Result<_, ModelManagerError>>()?,
                    behavior_fingerprint: protocol::Sha256Digest::of_bytes(b"pending"),
                    selection_fingerprint: protocol::Sha256Digest::of_bytes(b"pending"),
                })
            })
            .collect::<Result<Vec<_>, ModelManagerError>>()?;
        variants.sort_by(|left, right| left.id.cmp(&right.id));
        let static_headers = self
            .static_headers
            .iter()
            .map(|(name, value)| {
                Ok((
                    HeaderName::new(name.as_str())
                        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                    SafeStaticHeaderValue::new(value.as_str())
                        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, ModelManagerError>>()?;
        let setup_recipe = self.setup_recipe.clone();
        let auth_method = AuthMethodId::new(self.model.auth.method.clone())
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
        let family_id = ProviderRecipeId::new(self.model.family_id.clone())
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
        let protocol_recipe = ProtocolRecipeId::new(self.model.adapter_id.clone())
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
        let compiler_version = RecipeCompilerVersion::new(COMPILER_VERSION)
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
        let endpoint = self
            .model
            .endpoint
            .as_ref()
            .ok_or(ModelManagerError::RuntimeCompileFailed)?;
        let mut blueprint = CompiledSafeModelBlueprint {
            blueprint_fingerprint: protocol::Sha256Digest::of_bytes(b"pending"),
            selection: ModelSelection {
                model: self.key.clone(),
                variant: None,
            },
            source,
            config_override_fingerprint: protocol_digest(&self.config_override_fingerprint),
            setup_binding: FrozenSetupBinding {
                setup_recipe: setup_recipe.clone(),
                values: setup_values,
                setup_fingerprint: protocol_digest(&self.setup_fingerprint),
            },
            credential_binding: FrozenCredentialBinding {
                source: credential_source,
                auth_method: auth_method.clone(),
                fields: self
                    .model
                    .auth
                    .credential_fields
                    .iter()
                    .map(|field| AuthFieldName::new(field.clone()))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                parameters: self
                    .model
                    .auth
                    .safe_parameters
                    .iter()
                    .map(|(name, value)| {
                        Ok((
                            AuthParameterId::new(name.clone())
                                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                            FrozenAuthParameterValue::new(value.clone())
                                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                        ))
                    })
                    .collect::<Result<_, ModelManagerError>>()?,
                owned_headers: self
                    .model
                    .auth
                    .owned_headers
                    .iter()
                    .map(|header| {
                        HeaderName::new(header.clone())
                            .map_err(|_| ModelManagerError::RuntimeCompileFailed)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            },
            endpoint_identity: SafeEndpointIdentity::new(endpoint.clone())
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            provider_recipe: family_id,
            protocol_recipe,
            setup_recipe,
            auth_method,
            compiler_version,
            descriptor,
            defaults,
            options,
            static_headers,
            variants,
            behavior_fingerprint: protocol::Sha256Digest::of_bytes(b"pending"),
            selection_fingerprint: protocol::Sha256Digest::of_bytes(b"pending"),
        };
        blueprint.credential_binding.fields.sort();
        blueprint.credential_binding.owned_headers.sort();
        blueprint.behavior_fingerprint = behavior_fingerprint(&blueprint, &blueprint.selection)?;
        blueprint.selection_fingerprint = selection_fingerprint(&blueprint, &blueprint.selection)?;
        for index in 0..blueprint.variants.len() {
            let selection = ModelSelection {
                model: blueprint.selection.model.clone(),
                variant: Some(blueprint.variants[index].id.clone()),
            };
            blueprint.variants[index].behavior_fingerprint =
                behavior_fingerprint(&blueprint, &selection)?;
            blueprint.variants[index].selection_fingerprint =
                selection_fingerprint(&blueprint, &selection)?;
        }
        blueprint.blueprint_fingerprint = blueprint_fingerprint(&blueprint)?;
        Ok(blueprint)
    }
}

/// High-level connect request. Policy and store expectations are manager-owned.
#[derive(Clone, Debug)]
pub struct ProviderConnectRequest {
    pub provider_id: ProviderId,
    pub expected_catalog_revision: CatalogRevision,
    pub setup_values: BTreeMap<SetupFieldId, SafeSetupValue>,
    pub auth_method: AuthMethodId,
    pub auth_values: ProviderAuthValues,
    pub client_connect_id: ClientConnectId,
}

#[derive(Clone, Debug)]
pub struct ProviderDisconnectRequest {
    pub provider_id: ProviderId,
    pub expected_runtime_revision: RuntimeRevision,
    pub expected_provider_state_revision: ProviderStateRevision,
    pub expected_connection_generation: Option<ProviderConnectionGeneration>,
    pub client_request_id: ClientRequestId,
}

/// A mutation result whose optional publication was fully prepared before commit.
#[derive(Debug)]
pub struct ModelMutationResult<P> {
    pub mutation: ProviderStoreMutation,
    pub runtime: Arc<CompiledModelRuntime>,
    pub effective_auth: EffectiveCredentialSource,
    pub replayed: bool,
    pub publication: Option<P>,
}

/// Atomic manager for the current exact compiled model runtime. A run keeps
/// the runtime it resolved against alive itself, through its `Arc`.
pub struct ModelManager {
    store: ProviderStore,
    current: ArcSwap<CompiledModelRuntime>,
    mutation: Mutex<()>,
    chatgpt: Option<ChatGptInputs>,
}

/// The built-in ChatGPT provider: the signed-in account's token source and
/// the plan's model list, which becomes the provider's catalog row.
pub struct ChatGptManagerInputs {
    pub credentials: Arc<crate::chatgpt::ChatGptCredentials>,
    /// The plan's last known model list; the cached one at startup.
    pub models: Vec<crate::chatgpt::ChatGptModel>,
}

struct ChatGptInputs {
    credentials: Arc<crate::chatgpt::ChatGptCredentials>,
    token_source: crate::DynTokenSource,
    models: Mutex<Arc<Vec<crate::chatgpt::ChatGptModel>>>,
}

impl ModelManager {
    pub fn new(
        authored: BTreeMap<ProviderId, ProviderDefinition>,
        catalog: Arc<CatalogSnapshot>,
        store: ProviderStore,
    ) -> Result<Self, ModelManagerError> {
        Self::new_with_headers(authored, BTreeMap::new(), catalog, store)
    }

    pub fn new_with_headers(
        authored: BTreeMap<ProviderId, ProviderDefinition>,
        global_headers: BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>,
        catalog: Arc<CatalogSnapshot>,
        store: ProviderStore,
    ) -> Result<Self, ModelManagerError> {
        Self::new_with_chatgpt(authored, global_headers, catalog, store, None)
    }

    /// [`Self::new_with_headers`] with the built-in ChatGPT provider, which
    /// is listed only when `chatgpt` is given.
    pub fn new_with_chatgpt(
        authored: BTreeMap<ProviderId, ProviderDefinition>,
        global_headers: BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>,
        catalog: Arc<CatalogSnapshot>,
        store: ProviderStore,
        chatgpt: Option<ChatGptManagerInputs>,
    ) -> Result<Self, ModelManagerError> {
        let chatgpt = chatgpt.map(|inputs| ChatGptInputs {
            token_source: inputs.credentials.token_source(),
            credentials: inputs.credentials,
            models: Mutex::new(Arc::new(inputs.models)),
        });
        let store_snapshot = store.load()?;
        let initial = Arc::new(compile_runtime(
            None,
            Arc::new(authored),
            Arc::new(global_headers),
            with_builtin_providers(catalog, chatgpt.as_ref()),
            store_snapshot,
            chatgpt.as_ref().map(|inputs| &inputs.token_source),
            chatgpt
                .as_ref()
                .and_then(|inputs| inputs.credentials.account()),
        )?);
        Ok(Self {
            store,
            current: ArcSwap::from(initial),
            mutation: Mutex::new(()),
            chatgpt,
        })
    }

    /// Compiles with the built-in providers merged into `catalog`.
    fn compile(
        &self,
        previous: Option<&CompiledModelRuntime>,
        authored: Arc<BTreeMap<ProviderId, ProviderDefinition>>,
        global_headers: Arc<BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>>,
        catalog: Arc<CatalogSnapshot>,
        store: ProviderStoreSnapshot,
    ) -> Result<CompiledModelRuntime, ModelManagerError> {
        compile_runtime(
            previous,
            authored,
            global_headers,
            with_builtin_providers(catalog, self.chatgpt.as_ref()),
            store,
            self.chatgpt.as_ref().map(|inputs| &inputs.token_source),
            self.chatgpt
                .as_ref()
                .and_then(|inputs| inputs.credentials.account()),
        )
    }

    /// Recompiles and publishes when the signed-in ChatGPT account differs
    /// from the one the current runtime was compiled with.
    pub fn refresh_chatgpt_account<P>(
        &self,
        prepare_publication: impl FnOnce(&Arc<CompiledModelRuntime>) -> Result<P, ModelManagerError>,
    ) -> Result<Option<(Arc<CompiledModelRuntime>, P)>, ModelManagerError> {
        let Some(chatgpt) = &self.chatgpt else {
            return Ok(None);
        };
        let _guard = lock(&self.mutation);
        let current = self.current();
        if current.chatgpt_account == chatgpt.credentials.account() {
            return Ok(None);
        }
        let candidate = Arc::new(self.compile(
            Some(&current),
            Arc::clone(&current.authored),
            Arc::clone(&current.global_headers),
            Arc::clone(&current.catalog),
            current.store.clone(),
        )?);
        let publication = prepare_publication(&candidate)?;
        self.current.store(Arc::clone(&candidate));
        Ok(Some((candidate, publication)))
    }

    /// The built-in ChatGPT provider's sign-in, when the provider is built in.
    #[must_use]
    pub fn chatgpt(&self) -> Option<&Arc<crate::chatgpt::ChatGptCredentials>> {
        self.chatgpt.as_ref().map(|inputs| &inputs.credentials)
    }

    /// Replaces the ChatGPT plan's model list and publishes the runtime it
    /// compiles to. Without the built-in provider, or for a list of an
    /// account that is not the signed-in one, this changes nothing.
    pub fn replace_chatgpt_models<P>(
        &self,
        list: crate::chatgpt::ChatGptModelList,
        prepare_publication: impl FnOnce(&Arc<CompiledModelRuntime>) -> Result<P, ModelManagerError>,
    ) -> Result<Option<(Arc<CompiledModelRuntime>, P)>, ModelManagerError> {
        let Some(chatgpt) = &self.chatgpt else {
            return Ok(None);
        };
        let _guard = lock(&self.mutation);
        // A list fetched for an account that is no longer the signed-in
        // one is dropped; the new account's own fetch replaces it.
        if !chatgpt.credentials.is_signed_in_as(&list.subject) {
            return Ok(None);
        }
        let models = list.models;
        if **lock(&chatgpt.models) == models {
            return Ok(None);
        }
        *lock(&chatgpt.models) = Arc::new(models);
        let current = self.current();
        let candidate = Arc::new(self.compile(
            Some(&current),
            Arc::clone(&current.authored),
            Arc::clone(&current.global_headers),
            Arc::clone(&current.catalog),
            current.store.clone(),
        )?);
        let publication = prepare_publication(&candidate)?;
        self.current.store(Arc::clone(&candidate));
        Ok(Some((candidate, publication)))
    }

    #[must_use]
    pub fn current(&self) -> Arc<CompiledModelRuntime> {
        self.current.load_full()
    }

    pub fn connect<P>(
        &self,
        request: ProviderConnectRequest,
        prepare_publication: impl FnOnce(
            &Arc<CompiledModelRuntime>,
            &ProviderStoreMutation,
        ) -> Result<P, ModelManagerError>,
    ) -> Result<ModelMutationResult<P>, ModelManagerError> {
        let _guard = lock(&self.mutation);
        let current = self.current();
        let transaction = self.store.begin_transaction()?;
        let store_snapshot = transaction.snapshot();
        let mutation = normalize_connect(&current, &store_snapshot, request)?;
        match transaction.propose_connect(&mutation, &current.catalog.revision)? {
            ConnectProposal::Replay(replayed) => {
                let mutation = *replayed;
                Ok(ModelMutationResult {
                    effective_auth: effective_auth_for(&current, mutation_provider(&mutation)),
                    mutation,
                    runtime: current,
                    replayed: true,
                    publication: None,
                })
            }
            ConnectProposal::Proposed(proposal) => {
                let candidate = Arc::new(self.compile(
                    Some(&current),
                    Arc::clone(&current.authored),
                    Arc::clone(&current.global_headers),
                    Arc::clone(&current.catalog),
                    proposal.snapshot(),
                )?);
                let mutation = proposal.mutation().clone();
                let publication = prepare_publication(&candidate, &mutation)?;
                let effective_auth = effective_auth_for(&candidate, mutation_provider(&mutation));
                transaction.commit(*proposal).map_err(map_commit_error)?;
                self.current.store(Arc::clone(&candidate));
                Ok(ModelMutationResult {
                    mutation,
                    runtime: candidate,
                    effective_auth,
                    replayed: false,
                    publication: Some(publication),
                })
            }
        }
    }

    pub fn disconnect<P>(
        &self,
        request: ProviderDisconnectRequest,
        prepare_publication: impl FnOnce(
            &Arc<CompiledModelRuntime>,
            &ProviderStoreMutation,
        ) -> Result<P, ModelManagerError>,
    ) -> Result<ModelMutationResult<P>, ModelManagerError> {
        let _guard = lock(&self.mutation);
        let current = self.current();
        if matches!(
            current.authored.get(&request.provider_id),
            Some(ProviderDefinition::Custom(_))
        ) {
            return Err(ModelManagerError::CustomProviderNotStoreBacked);
        }
        let transaction = self.store.begin_transaction()?;
        let snapshot = transaction.snapshot();
        let mutation = DisconnectMutation {
            client_request_id: request.client_request_id,
            provider_id: request.provider_id,
            expected_runtime_revision: request.expected_runtime_revision,
            expected_provider_state_revision: request.expected_provider_state_revision,
            expected_store_generation: snapshot.generation(),
            expected_store_revision: snapshot.store_revision().clone(),
            expected_connection_generation: request.expected_connection_generation,
        };
        match transaction.propose_disconnect(&mutation, current.runtime_revision())? {
            DisconnectProposal::Replay(replayed) => {
                let mutation = *replayed;
                Ok(ModelMutationResult {
                    effective_auth: effective_auth_for(&current, mutation_provider(&mutation)),
                    mutation,
                    runtime: current,
                    replayed: true,
                    publication: None,
                })
            }
            DisconnectProposal::Proposed(proposal) => {
                let candidate = Arc::new(self.compile(
                    Some(&current),
                    Arc::clone(&current.authored),
                    Arc::clone(&current.global_headers),
                    Arc::clone(&current.catalog),
                    proposal.snapshot(),
                )?);
                let mutation = proposal.mutation().clone();
                let publication = prepare_publication(&candidate, &mutation)?;
                let effective_auth = effective_auth_for(&candidate, mutation_provider(&mutation));
                transaction.commit(*proposal).map_err(map_commit_error)?;
                self.current.store(Arc::clone(&candidate));
                Ok(ModelMutationResult {
                    mutation,
                    runtime: candidate,
                    effective_auth,
                    replayed: false,
                    publication: Some(publication),
                })
            }
        }
    }

    /// Recompiles and publishes another process's newer provider-store generation.
    pub fn reload_store_if_changed<P>(
        &self,
        prepare_publication: impl FnOnce(&Arc<CompiledModelRuntime>) -> Result<P, ModelManagerError>,
    ) -> Result<Option<(Arc<CompiledModelRuntime>, P)>, ModelManagerError> {
        let _guard = lock(&self.mutation);
        let current = self.current();
        let Some(store) = self.store.reload_if_changed(current.store.generation())? else {
            return Ok(None);
        };
        let candidate = Arc::new(self.compile(
            Some(&current),
            Arc::clone(&current.authored),
            Arc::clone(&current.global_headers),
            Arc::clone(&current.catalog),
            store,
        )?);
        let publication = prepare_publication(&candidate)?;
        self.current.store(Arc::clone(&candidate));
        Ok(Some((candidate, publication)))
    }

    /// Atomically recompiles a config/catalog replacement before publication.
    pub fn reload_inputs<P>(
        &self,
        authored: BTreeMap<ProviderId, ProviderDefinition>,
        catalog: Arc<CatalogSnapshot>,
        prepare_publication: impl FnOnce(&Arc<CompiledModelRuntime>) -> Result<P, ModelManagerError>,
    ) -> Result<(Arc<CompiledModelRuntime>, P), ModelManagerError> {
        let headers = self.current().global_headers.as_ref().clone();
        self.reload_configuration(authored, headers, catalog, prepare_publication)
    }

    /// [`Self::reload_inputs`] with new global headers as well, as a
    /// configuration reload brings them.
    pub fn reload_configuration<P>(
        &self,
        authored: BTreeMap<ProviderId, ProviderDefinition>,
        global_headers: BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>,
        catalog: Arc<CatalogSnapshot>,
        prepare_publication: impl FnOnce(&Arc<CompiledModelRuntime>) -> Result<P, ModelManagerError>,
    ) -> Result<(Arc<CompiledModelRuntime>, P), ModelManagerError> {
        let _guard = lock(&self.mutation);
        let current = self.current();
        let store = self.store.load()?;
        let global_headers = if *current.global_headers == global_headers {
            Arc::clone(&current.global_headers)
        } else {
            Arc::new(global_headers)
        };
        let candidate = Arc::new(self.compile(
            Some(&current),
            Arc::new(authored),
            global_headers,
            catalog,
            store,
        )?);
        let publication = prepare_publication(&candidate)?;
        self.current.store(Arc::clone(&candidate));
        Ok((candidate, publication))
    }
}

impl fmt::Debug for ModelManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelManager")
            .field("current", &self.current())
            .finish_non_exhaustive()
    }
}

/// `catalog` with the built-in providers' current rows: the ChatGPT row when
/// the provider is built in, and no ChatGPT row otherwise. The catalog is
/// copied only when its row differs.
fn with_builtin_providers(
    catalog: Arc<CatalogSnapshot>,
    chatgpt: Option<&ChatGptInputs>,
) -> Arc<CatalogSnapshot> {
    let id =
        ProviderId::new(crate::chatgpt::PROVIDER_ID).expect("the ChatGPT provider ID is valid");
    let wanted = chatgpt.map(|inputs| {
        let models = Arc::clone(&lock(&inputs.models));
        let openai = ProviderId::new("openai").ok().and_then(|openai| {
            catalog
                .provider(&openai)
                .and_then(|entry| entry.record.clone())
        });
        crate::chatgpt::provider_entry(&models, openai.as_ref())
    });
    if catalog.provider(&id) == wanted.as_ref() {
        return catalog;
    }
    let mut merged = (*catalog).clone();
    let mut providers = (*merged.providers).clone();
    match wanted {
        Some(entry) => {
            providers.insert(id, entry);
        }
        None => {
            providers.remove(&id);
        }
    }
    merged.providers = Arc::new(providers);
    Arc::new(merged)
}

fn validate_unresolved_managed_cache(
    provider_id: &ProviderId,
    provider: &ModelsDevProvider,
    stored: Option<&StoredManagedConnection>,
) -> Result<(), ModelManagerError> {
    let Some(cache) = provider.cache.as_ref() else {
        return Ok(());
    };
    cache
        .validate_supported_shape()
        .map_err(|reason| ModelManagerError::ProviderCache {
            provider: provider_id.clone(),
            reason,
        })?;
    let Some(recipe) = stored
        .and_then(|connection| family_registry().by_npm(connection.policy.package_claim.as_str()))
    else {
        return Ok(());
    };
    let adapter = managed_provider_adapter(recipe.family, None, None);
    crate::authoring::validate_provider_cache(Some(cache), adapter.id()).map_err(|reason| {
        ModelManagerError::ProviderCache {
            provider: provider_id.clone(),
            reason,
        }
    })
}

/// Compiles a complete runtime. A catalog-backed provider whose inputs are
/// unchanged since `previous` reuses that runtime's compiled models (and their
/// executables) instead of compiling them again.
fn compile_runtime(
    previous: Option<&CompiledModelRuntime>,
    authored: Arc<BTreeMap<ProviderId, ProviderDefinition>>,
    global_headers: Arc<BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>>,
    catalog: Arc<CatalogSnapshot>,
    store: ProviderStoreSnapshot,
    chatgpt_token: Option<&crate::DynTokenSource>,
    chatgpt_account: Option<crate::chatgpt::AccountSummary>,
) -> Result<CompiledModelRuntime, ModelManagerError> {
    let registry = family_registry();
    let compiler = DynamicCompiler::family_registry();
    let mut provider_ids = catalog.providers.keys().cloned().collect::<BTreeSet<_>>();
    provider_ids.extend(
        authored
            .iter()
            .filter(|(_, definition)| definition.managed().is_some())
            .map(|(id, _)| id.clone()),
    );
    provider_ids.extend(store.providers().keys().cloned());

    let reusable = previous.filter(|previous| {
        previous.catalog.revision == catalog.revision
            && (Arc::ptr_eq(&previous.global_headers, &global_headers)
                || previous.global_headers == global_headers)
    });
    let mut providers = Vec::new();
    let mut models = BTreeMap::new();
    let mut unavailable = BTreeMap::new();
    let mut managed = BTreeMap::new();
    for provider_id in provider_ids {
        // Authored custom providers take precedence over catalog and
        // provider-store entries for the same ID.
        if matches!(
            authored.get(&provider_id),
            Some(ProviderDefinition::Custom(_))
        ) {
            continue;
        }
        let reused = reusable.and_then(|previous| {
            previous
                .managed
                .get(&provider_id)
                .filter(|_| {
                    managed_inputs_unchanged(previous, &provider_id, &authored, &catalog, &store)
                })
                .cloned()
        });
        let compiled = match reused {
            Some(compiled) => compiled,
            None => Arc::new(compile_managed_provider(
                &provider_id,
                &authored,
                &global_headers,
                &catalog,
                &store,
                chatgpt_token,
            )?),
        };
        for model in &compiled.models {
            if models
                .insert(model.key.clone(), Arc::clone(model))
                .is_some()
            {
                return Err(ModelManagerError::DuplicateModel(model.key.clone()));
            }
        }
        for model in &compiled.unavailable {
            if models.contains_key(&model.key)
                || unavailable
                    .insert(model.key.clone(), Arc::clone(model))
                    .is_some()
            {
                return Err(ModelManagerError::DuplicateModel(model.key.clone()));
            }
        }
        providers.push(compiled.state.clone());
        managed.insert(provider_id, compiled);
    }

    for (provider_id, definition) in authored.iter() {
        let ProviderDefinition::Custom(custom) = definition else {
            continue;
        };
        let compiled =
            compiler.compile_custom_with_headers(provider_id, custom, &global_headers)?;
        let fingerprint = safe_definition_fingerprint(provider_id, definition);
        let setup_recipe = crate::adapters::custom_setup_recipe(
            OvenAdapterFamily::parse(custom.adaptor.as_str())
                .ok_or(ModelManagerError::RuntimeCompileFailed)?,
        );
        let setup_values = normalized_setup_values(setup_recipe, &custom.setup)?;
        let setup_fingerprint = setup_fingerprint(&setup_values);
        let credential_source = if custom.auth.method.as_str() == "no-auth-v1" {
            EffectiveCredentialSource::NoAuth
        } else {
            EffectiveCredentialSource::AuthoredOverride
        };
        let credentials = ExecutableCredentialMaterial {
            method: custom.auth.method.as_str().to_owned(),
            values: custom
                .auth
                .values
                .iter()
                .map(|(field, value)| (field.clone(), value.expose().to_owned()))
                .collect(),
            token_source: None,
        };
        for (model_id, model) in compiled.models {
            let key = ModelKey::new(provider_id.clone(), model_id)
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
            let (executable, variant_executables) =
                compile_behaviors(provider_id, &model, &model.headers, &credentials)?;
            let static_headers = model.headers.clone();
            let runtime_model = CompiledRuntimeModel {
                key: key.clone(),
                model,
                source: RuntimeProviderSource::Custom {
                    safe_definition_fingerprint: fingerprint.clone(),
                },
                config_override_fingerprint: fingerprint.clone(),
                setup_values: setup_values.clone(),
                setup_fingerprint: setup_fingerprint.clone(),
                setup_recipe: ProviderSetupRecipeId::new(setup_recipe.id)
                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                credential_source,
                static_headers,
                executable,
                variant_executables,
            };
            if models.contains_key(&key) || unavailable.contains_key(&key) {
                return Err(ModelManagerError::DuplicateModel(key));
            }
            if runtime_model.model.status == CompiledModelStatus::Available {
                models.insert(key, Arc::new(runtime_model));
            } else {
                unavailable.insert(key, Arc::new(UnavailableModel::of(&runtime_model)));
            }
        }
    }

    providers.sort_by(|left, right| left.id.cmp(&right.id));
    let mut revision_inputs = models
        .iter()
        .map(|(key, model)| {
            (
                key,
                &model.model.behavior_fingerprint,
                model.credential_source,
                &model.setup_fingerprint,
                &model.config_override_fingerprint,
            )
        })
        .chain(unavailable.iter().map(|(key, model)| {
            (
                key,
                &model.behavior_fingerprint,
                model.credential_source,
                &model.setup_fingerprint,
                &model.config_override_fingerprint,
            )
        }))
        .collect::<Vec<_>>();
    revision_inputs.sort_by_key(|inputs| inputs.0);
    let model_revision = revision::<ModelRevision, _>(
        "cookie-agent/model-runtime/v1",
        &revision_inputs,
        ModelRevision::new,
    )?;
    let runtime_revision = revision::<RuntimeRevision, _>(
        "cookie-agent/model-manager-runtime/v1",
        &(
            registry.revision(),
            &catalog.revision,
            store.provider_state_revision(),
            &model_revision,
        ),
        RuntimeRevision::new,
    )?;
    Ok(CompiledModelRuntime {
        authored,
        global_headers,
        catalog,
        store,
        recipe_registry_revision: registry.revision(),
        model_revision,
        runtime_revision,
        providers: Arc::new(providers),
        models: Arc::new(models),
        unavailable: Arc::new(unavailable),
        managed: Arc::new(managed),
        chatgpt_account,
    })
}

/// Whether `provider_id`'s compile inputs, other than the catalog revision and
/// global headers the caller already compared, match `previous`.
fn managed_inputs_unchanged(
    previous: &CompiledModelRuntime,
    provider_id: &ProviderId,
    authored: &Arc<BTreeMap<ProviderId, ProviderDefinition>>,
    catalog: &CatalogSnapshot,
    store: &ProviderStoreSnapshot,
) -> bool {
    // Authored definitions have no equality; an unchanged authored map is
    // the same allocation, and most providers have no definition at all.
    let authored_unchanged = match (
        previous.authored.get(provider_id),
        authored.get(provider_id),
    ) {
        (None, None) => true,
        (Some(_), Some(_)) => Arc::ptr_eq(&previous.authored, authored),
        _ => false,
    };
    authored_unchanged
        && previous.store.provider(provider_id) == store.provider(provider_id)
        && (Arc::ptr_eq(&previous.catalog.providers, &catalog.providers)
            || previous.catalog.provider(provider_id) == catalog.provider(provider_id))
}

/// Compiles one catalog-backed (or removed, store-only) provider.
fn compile_managed_provider(
    provider_id: &ProviderId,
    authored: &BTreeMap<ProviderId, ProviderDefinition>,
    global_headers: &BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>,
    catalog: &CatalogSnapshot,
    store: &ProviderStoreSnapshot,
    chatgpt_token: Option<&crate::DynTokenSource>,
) -> Result<CompiledManagedProvider, ModelManagerError> {
    let registry = family_registry();
    let compiler = DynamicCompiler::family_registry();
    let mut models = Vec::new();
    let mut unavailable = Vec::new();
    let authored_managed = match authored.get(provider_id) {
        Some(definition) => definition.managed(),
        _ => None,
    };
    let stored = store.provider(provider_id);
    let entry = catalog.provider(provider_id);
    if let Some(provider) = authored_managed
        && provider.cache.is_some()
    {
        if let Some(record) = entry.and_then(|entry| entry.record.as_ref()) {
            let family =
                registry
                    .classify(record)
                    .ok_or_else(|| ModelManagerError::ProviderCache {
                        provider: provider_id.clone(),
                        reason: "cache configuration requires a supported provider family".into(),
                    })?;
            validate_managed_cache(record, Some(provider), family)?;
        } else {
            validate_unresolved_managed_cache(provider_id, provider, stored)?;
        }
    }
    let presence = if entry.is_some() {
        ProviderPresence::Current
    } else {
        ProviderPresence::Removed
    };
    let mut state = CompiledProviderState {
        id: provider_id.clone(),
        display_name: entry
            .and_then(|entry| entry.record.as_ref())
            .map_or_else(|| provider_id.to_string(), |record| record.name.clone()),
        presence,
        support_reason: None,
        retained_family_match: None,
        authored: authored_managed.is_some(),
        stored: stored.is_some(),
        effective_auth: EffectiveCredentialSource::Unavailable,
        durable_connection: stored.map(StoredManagedConnection::descriptor),
        unsupported_models: Vec::new(),
    };
    let Some(record) = entry.and_then(|entry| entry.record.as_ref()) else {
        if let Some(reason) = entry.and_then(|entry| entry.quarantine.as_ref()) {
            state.support_reason = Some(reason.code().to_owned());
        } else {
            let retained_match = stored.map_or(
                RetainedFamilyMatch::RemovedWithoutRetainedFamilyMatch,
                |connection| retained_family_match(provider_id, connection),
            );
            state.retained_family_match = Some(retained_match);
            state.support_reason = retained_match.reason().map(str::to_owned);
            if retained_match == RetainedFamilyMatch::SupportedRemoved {
                state.effective_auth = EffectiveCredentialSource::ProviderStore;
            }
        }
        return Ok(CompiledManagedProvider {
            state,
            models,
            unavailable,
        });
    };
    let Some(family) = registry.classify(record) else {
        state.support_reason = Some("no_known_protocol_family".to_owned());
        return Ok(CompiledManagedProvider {
            state,
            models,
            unavailable,
        });
    };
    let effective = effective_managed(provider_id, record, family, authored_managed, stored)?;
    state.effective_auth = effective.credential_source;
    let compiled = compiler.compile_managed_with_headers(
        catalog.revision.as_str(),
        record,
        Some(&effective.provider),
        global_headers,
    );
    let compiled = match compiled {
        Ok(compiled) => compiled,
        Err(DynamicCompileError::UnsupportedProvider) => {
            state.support_reason = Some("no_known_protocol_family".to_owned());
            return Ok(CompiledManagedProvider {
                state,
                models,
                unavailable,
            });
        }
        Err(error) if authored_managed.is_none() && stored.is_none() => {
            state.support_reason = Some(error.to_string());
            return Ok(CompiledManagedProvider {
                state,
                models,
                unavailable,
            });
        }
        Err(error) => return Err(ModelManagerError::DynamicCompile(error)),
    };
    state.unsupported_models = compiled.unsupported_models;
    for (model_id, model) in compiled.models {
        let key = ModelKey::new(provider_id.clone(), model_id)
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
        let model = with_effective_status(model, effective.credential_source);
        let model_credentials = if model.status == CompiledModelStatus::Available {
            let mut credentials = mapped_credentials(&effective.credentials, &model.auth)?;
            if credentials.method == crate::recipes::CHATGPT_SIGN_IN_METHOD {
                credentials.token_source = chatgpt_token.cloned();
            }
            credentials
        } else {
            ExecutableCredentialMaterial {
                method: model.auth.method.clone(),
                values: BTreeMap::new(),
                token_source: None,
            }
        };
        let (executable, variant_executables) =
            compile_behaviors(provider_id, &model, &model.headers, &model_credentials)?;
        let model_recipe = family_registry()
            .by_npm(&model.effective_npm)
            .ok_or(ModelManagerError::RuntimeCompileFailed)?;
        let runtime_model = CompiledRuntimeModel {
            key: key.clone(),
            source: RuntimeProviderSource::Managed {
                family_id: ProviderRecipeId::new(model.family_id.clone())
                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                source_record_digest: effective.source_record_digest.clone(),
                recipe_fingerprint: retained_recipe_fingerprint(model_recipe, &model.auth.method)?,
                package_claim: model.effective_npm.clone(),
            },
            config_override_fingerprint: effective.config_fingerprint.clone(),
            setup_values: effective.setup_values.clone(),
            setup_fingerprint: effective.setup_fingerprint.clone(),
            setup_recipe: ProviderSetupRecipeId::new("family-derived-setup-v1")
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            credential_source: effective.credential_source,
            static_headers: model.headers.clone(),
            model,
            executable,
            variant_executables,
        };
        if runtime_model.model.status == CompiledModelStatus::Available {
            models.push(Arc::new(runtime_model));
        } else {
            unavailable.push(Arc::new(UnavailableModel::of(&runtime_model)));
        }
    }
    Ok(CompiledManagedProvider {
        state,
        models,
        unavailable,
    })
}

struct EffectiveManaged {
    provider: ModelsDevProvider,
    credential_source: EffectiveCredentialSource,
    setup_values: BTreeMap<SetupFieldId, SafeSetupValue>,
    setup_fingerprint: Sha256Digest,
    source_record_digest: Sha256Digest,
    config_fingerprint: Sha256Digest,
    credentials: ExecutableCredentialMaterial,
}

fn effective_managed(
    provider_id: &ProviderId,
    record: &crate::catalog::CatalogProviderRecord,
    recipe: &'static FamilyRecipe,
    authored: Option<&ModelsDevProvider>,
    stored: Option<&StoredManagedConnection>,
) -> Result<EffectiveManaged, ModelManagerError> {
    let source_record_digest = validated_provider_source_digest(record)?;
    let config_fingerprint = authored.map_or_else(no_authored_override_fingerprint, |authored| {
        safe_definition_fingerprint(
            provider_id,
            &ProviderDefinition::ModelsDev(authored.clone()),
        )
    });
    let authored_setup = authored.filter(|value| !value.setup.is_empty());
    let stored_endpoint = stored
        .map(|connection| resolved_provider_endpoint(record, recipe, &connection.setup_values))
        .transpose()?;
    let store_eligible = authored.is_none_or(|value| value.base_url.is_none())
        && stored.is_some_and(|connection| {
            retained_recipe_for_endpoint(connection, provider_id, stored_endpoint.as_deref())
                .is_some_and(|retained| retained.family == recipe.family)
        });
    let setup_input = authored_setup.map(|value| &value.setup).or_else(|| {
        store_eligible
            .then_some(stored)
            .flatten()
            .map(|value| &value.setup_values)
    });
    let setup_values = setup_input.cloned().unwrap_or_default();
    let setup_fingerprint = setup_fingerprint(&setup_values);

    // Providers need no credentials when their catalog entry declares no
    // credential variable, or, once authored, when their endpoint (authored
    // base_url, else catalog API URL) is a loopback URL: a local server such
    // as LM Studio, Ollama, or QVAC. Local catalog providers stay opt-in so
    // servers that are not running never show up as available.
    let local = recipe.family != crate::recipes::FamilyKind::ChatGpt
        && record.environment.is_empty()
        || authored.is_some_and(|authored| {
            authored
                .base_url
                .as_ref()
                .map(crate::authoring::EndpointUrl::as_str)
                .or(record.api.as_deref())
                .is_some_and(crate::adapters::is_loopback_url)
        });
    let no_auth_method = if auth_method(recipe.default_auth_method)
        .is_some_and(|method| method.credentials.is_empty())
    {
        Some(recipe.default_auth_method)
    } else {
        local.then_some("no-auth-v1")
    };
    let credential_source = if authored.is_some_and(|value| value.api_key.is_some()) {
        EffectiveCredentialSource::AuthoredApiKey
    } else if authored.is_some_and(|value| value.auth_override.is_some()) {
        EffectiveCredentialSource::AuthoredOverride
    } else if store_eligible
        && stored.is_some_and(|connection| {
            connection.setup_fingerprint == setup_fingerprint
                && recipe
                    .allowed_auth_methods
                    .contains(&connection.auth_method.as_str())
        })
    {
        EffectiveCredentialSource::ProviderStore
    } else if no_auth_method.is_some() {
        EffectiveCredentialSource::NoAuth
    } else {
        EffectiveCredentialSource::Unavailable
    };

    let mut provider = authored.cloned().unwrap_or(ModelsDevProvider {
        base_url: None,
        setup: BTreeMap::new(),
        api_key: None,
        auth_override: None,
        cache: None,
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    });
    provider.setup = setup_values.clone();
    let credentials = match credential_source {
        EffectiveCredentialSource::AuthoredApiKey => ExecutableCredentialMaterial {
            method: recipe.default_auth_method.to_owned(),
            values: BTreeMap::from([(
                AuthFieldName::new("api_key")
                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                authored
                    .and_then(|value| value.api_key.as_ref())
                    .ok_or(ModelManagerError::RuntimeCompileFailed)?
                    .expose()
                    .to_owned(),
            )]),
            token_source: None,
        },
        EffectiveCredentialSource::AuthoredOverride => {
            let override_ = authored
                .and_then(|value| value.auth_override.as_ref())
                .ok_or(ModelManagerError::RuntimeCompileFailed)?;
            ExecutableCredentialMaterial {
                method: override_.method.as_str().to_owned(),
                values: override_
                    .values
                    .iter()
                    .map(|(field, value)| (field.clone(), value.expose().to_owned()))
                    .collect(),
                token_source: None,
            }
        }
        EffectiveCredentialSource::ProviderStore => {
            let connection = stored.ok_or(ModelManagerError::RuntimeCompileFailed)?;
            ExecutableCredentialMaterial {
                method: connection.auth_method.as_str().to_owned(),
                values: connection
                    .credential_fields()
                    .map(|field| {
                        Ok((
                            field.clone(),
                            connection
                                .credential(field)
                                .ok_or(ModelManagerError::RuntimeCompileFailed)?
                                .to_owned(),
                        ))
                    })
                    .collect::<Result<_, ModelManagerError>>()?,
                token_source: None,
            }
        }
        EffectiveCredentialSource::NoAuth => ExecutableCredentialMaterial {
            method: no_auth_method
                .ok_or(ModelManagerError::RuntimeCompileFailed)?
                .to_owned(),
            values: BTreeMap::new(),
            token_source: None,
        },
        EffectiveCredentialSource::Unavailable => ExecutableCredentialMaterial {
            method: recipe.default_auth_method.to_owned(),
            values: BTreeMap::new(),
            token_source: None,
        },
    };
    if credential_source == EffectiveCredentialSource::ProviderStore {
        let connection = stored.expect("store credential source has a connection");
        provider.api_key = None;
        provider.auth_override = Some(AuthOverride {
            method: connection.auth_method.clone(),
            values: connection
                .credential_fields()
                .map(|field| {
                    Ok((
                        field.clone(),
                        SecretString::new("present")
                            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                    ))
                })
                .collect::<Result<_, ModelManagerError>>()?,
        });
    } else if credential_source == EffectiveCredentialSource::NoAuth {
        provider.api_key = None;
        provider.auth_override = Some(AuthOverride {
            method: AuthMethodId::new(
                no_auth_method.ok_or(ModelManagerError::RuntimeCompileFailed)?,
            )
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            values: BTreeMap::new(),
        });
    }
    Ok(EffectiveManaged {
        provider,
        credential_source,
        setup_values,
        setup_fingerprint,
        source_record_digest,
        config_fingerprint,
        credentials,
    })
}

fn compile_behaviors(
    provider_id: &ProviderId,
    model: &CompiledDynamicModel,
    static_headers: &BTreeMap<crate::HeaderName, crate::SafeStaticHeaderValue>,
    credentials: &ExecutableCredentialMaterial,
) -> Result<
    (
        Option<ExecutableBehavior>,
        BTreeMap<cookie_agent_identity::VariantId, ExecutableBehavior>,
    ),
    ModelManagerError,
> {
    if model.status != CompiledModelStatus::Available {
        return Ok((None, BTreeMap::new()));
    }
    let headers = static_headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_str().to_owned()))
        .collect::<BTreeMap<_, _>>();
    let capabilities = oven_capabilities(&model.capabilities, model.adapter)?;
    let base = compile_executable(
        provider_id.as_str(),
        model,
        capabilities.clone(),
        headers.clone(),
        credentials,
        ExecutableBehaviorInput {
            options: &model.options,
            reasoning: None,
        },
    )?;
    let executable = ExecutableBehavior {
        adapter: model.adapter,
        model: base.model,
        defaults: crate::ResolvedRequestDefaults {
            request: model.defaults.clone(),
            reasoning: None,
        },
        provider_options: base.provider_options,
        behavior_fingerprint: model.behavior_fingerprint.clone(),
        cached_content_parent: google_cached_content_parent(model),
        compacts_in_stream: model.in_stream_compaction
            && model.adapter == OvenAdapterFamily::OpenaiResponses,
    };
    let variants = model
        .variants
        .iter()
        .map(|(id, variant)| {
            let selected = model.selected(&variant.options, variant.model_id.as_ref())?;
            let compiled = compile_executable(
                provider_id.as_str(),
                &selected,
                oven_capabilities(&selected.capabilities, selected.adapter)?,
                variant
                    .headers
                    .iter()
                    .map(|(name, value)| (name.as_str().to_owned(), value.as_str().to_owned()))
                    .collect(),
                credentials,
                ExecutableBehaviorInput {
                    options: &variant.options,
                    reasoning: variant.reasoning.as_ref(),
                },
            )?;
            let behavior_fingerprint = safe_hash(
                "cookie-agent/model-variant/v1",
                &(
                    id,
                    &variant.defaults,
                    &variant.options,
                    &variant.reasoning,
                    &selected.wire_model_id,
                ),
            );
            Ok((
                id.clone(),
                ExecutableBehavior {
                    adapter: selected.adapter,
                    model: compiled.model,
                    defaults: crate::ResolvedRequestDefaults {
                        request: variant.defaults.clone(),
                        reasoning: variant.reasoning.clone(),
                    },
                    provider_options: compiled.provider_options,
                    behavior_fingerprint,
                    cached_content_parent: google_cached_content_parent(&selected),
                    compacts_in_stream: selected.in_stream_compaction,
                },
            ))
        })
        .collect::<Result<BTreeMap<_, _>, ModelManagerError>>()?;
    Ok((Some(executable), variants))
}

fn mapped_credentials(
    source: &ExecutableCredentialMaterial,
    target: &CompiledAuthShape,
) -> Result<ExecutableCredentialMaterial, ModelManagerError> {
    if target.source == AuthSourceCategory::Unavailable {
        return Ok(ExecutableCredentialMaterial {
            method: target.method.clone(),
            values: BTreeMap::new(),
            token_source: None,
        });
    }
    let values = target
        .credential_fields
        .iter()
        .map(|target_field| {
            let source_field =
                crate::recipes::compatible_credential_field(&source.method, target_field)
                    .ok_or(ModelManagerError::RuntimeCompileFailed)?;
            let value = source
                .values
                .iter()
                .find(|(field, _)| field.as_str() == source_field)
                .map(|(_, value)| value.clone());
            if value.is_none()
                && auth_method(&target.method).is_some_and(|method| {
                    method
                        .credentials
                        .iter()
                        .any(|field| field.name == target_field && field.required)
                })
            {
                return Err(ModelManagerError::RuntimeCompileFailed);
            }
            value
                .map(|value| {
                    AuthFieldName::new(target_field.clone())
                        .map(|field| (field, value))
                        .map_err(|_| ModelManagerError::RuntimeCompileFailed)
                })
                .transpose()
        })
        .filter_map(Result::transpose)
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(ExecutableCredentialMaterial {
        method: target.method.clone(),
        values,
        token_source: None,
    })
}

#[must_use]
pub fn retained_family_match(
    provider_id: &ProviderId,
    connection: &StoredManagedConnection,
) -> RetainedFamilyMatch {
    if retained_recipe(connection, provider_id).is_some() {
        RetainedFamilyMatch::SupportedRemoved
    } else {
        RetainedFamilyMatch::RemovedWithoutRetainedFamilyMatch
    }
}

pub(crate) fn validated_provider_source_digest(
    record: &crate::catalog::CatalogProviderRecord,
) -> Result<Sha256Digest, ModelManagerError> {
    canonical_state_fingerprint(b"cookie-agent/catalog-provider-source/v1\0", record)
        .map_err(ModelManagerError::from)
}

pub(crate) fn retained_recipe_fingerprint(
    recipe: &FamilyRecipe,
    selected_auth_method: &str,
) -> Result<Sha256Digest, ModelManagerError> {
    let registry = family_registry();
    let auth = auth_method(selected_auth_method).ok_or(ModelManagerError::UnsupportedAuthMethod)?;
    canonical_state_fingerprint(
        b"cookie-agent/retained-provider-recipe/v1\0",
        &(
            registry.revision(),
            COMPILER_VERSION,
            recipe,
            auth,
            "catalog-derived-model-semantics-v1",
        ),
    )
    .map_err(ModelManagerError::from)
}

pub(crate) fn retained_recipe_package(recipe: &FamilyRecipe) -> Option<&'static str> {
    Some(recipe.npm)
}

fn retained_recipe(
    connection: &StoredManagedConnection,
    provider_id: &ProviderId,
) -> Option<&'static FamilyRecipe> {
    retained_recipe_for_endpoint(connection, provider_id, None)
}

fn retained_recipe_for_endpoint(
    connection: &StoredManagedConnection,
    provider_id: &ProviderId,
    current_endpoint: Option<&str>,
) -> Option<&'static FamilyRecipe> {
    if &connection.provider_id != provider_id {
        return None;
    }
    let package = connection.policy.package_claim.as_str();
    let recipe = family_registry().by_npm(package)?;
    let auth = auth_method(connection.auth_method.as_str())?;
    let credential_fields = connection
        .credential_fields()
        .map(AuthFieldName::as_str)
        .collect::<Vec<_>>();
    let expected_fields = auth
        .credentials
        .iter()
        .map(|credential| credential.name)
        .collect::<Vec<_>>();
    let recipe_fingerprint =
        retained_recipe_fingerprint(recipe, connection.auth_method.as_str()).ok()?;
    // Endpoint identity is only enforced when the caller can resolve the
    // current catalog endpoint. Callers without catalog access (a
    // removed-provider reconnect) cannot perform this check:
    // comparing against the family default endpoint would falsely reject
    // nested providers whose catalog endpoint differs from the default.
    if current_endpoint
        .is_some_and(|endpoint| connection.policy.default_endpoint_identity.as_str() != endpoint)
    {
        return None;
    }
    (connection.policy.family_id.as_str() == recipe.family.id()
        && connection.policy.adapter_id.as_str() == recipe.family.id()
        && connection.policy.setup_recipe.as_str() == "family-derived-setup-v1"
        && connection.policy.compiler_version.as_str() == COMPILER_VERSION
        && recipe
            .allowed_auth_methods
            .contains(&connection.auth_method.as_str())
        && connection.policy.package_claim.as_str() == package
        && connection.policy.recipe_fingerprint == recipe_fingerprint
        && connection.setup_fingerprint == setup_fingerprint(&connection.setup_values)
        && credential_fields == expected_fields)
        .then_some(recipe)
}

fn with_effective_status(
    mut model: CompiledDynamicModel,
    source: EffectiveCredentialSource,
) -> CompiledDynamicModel {
    if model.setup.is_none() {
        model.status = CompiledModelStatus::SetupUnavailable;
    } else if source == EffectiveCredentialSource::Unavailable
        || model.auth.source == AuthSourceCategory::Unavailable
    {
        model.status = CompiledModelStatus::CredentialsUnavailable;
    } else {
        model.status = CompiledModelStatus::Available;
    }
    model
}

fn matched_family(
    registry: FamilyRecipeRegistry,
    record: &crate::catalog::CatalogProviderRecord,
) -> Result<&'static FamilyRecipe, ModelManagerError> {
    registry
        .classify(record)
        .ok_or(ModelManagerError::UnsupportedProvider)
}

fn normalize_connect(
    current: &CompiledModelRuntime,
    store: &ProviderStoreSnapshot,
    request: ProviderConnectRequest,
) -> Result<ConnectMutation, ModelManagerError> {
    if matches!(
        current.authored.get(&request.provider_id),
        Some(ProviderDefinition::Custom(_))
    ) {
        return Err(ModelManagerError::CustomProviderNotStoreBacked);
    }
    let (recipe, package_claim, source_record_digest, catalog_revision) = if let Some(record) =
        current
            .catalog
            .provider(&request.provider_id)
            .and_then(|entry| entry.record.as_ref())
    {
        let recipe = matched_family(family_registry(), record)?;
        (
            recipe,
            retained_recipe_package(recipe)
                .ok_or(ModelManagerError::RuntimeCompileFailed)?
                .to_owned(),
            validated_provider_source_digest(record)?,
            current.catalog.revision.clone(),
        )
    } else if let Some(connection) = store.provider(&request.provider_id) {
        let recipe = retained_recipe(connection, &request.provider_id)
            .ok_or(ModelManagerError::RemovedWithoutRetainedRecipeMatch)?;
        (
            recipe,
            retained_recipe_package(recipe)
                .ok_or(ModelManagerError::RemovedWithoutRetainedRecipeMatch)?
                .to_owned(),
            connection.policy.source_record_digest.clone(),
            current.catalog.revision.clone(),
        )
    } else {
        return Err(ModelManagerError::UnknownProvider);
    };
    let setup_values = request.setup_values.clone();
    let method = auth_method(request.auth_method.as_str())
        .filter(|method| recipe.allowed_auth_methods.contains(&method.id))
        .ok_or(ModelManagerError::UnsupportedAuthMethod)?;
    let actual = request
        .auth_values
        .field_names()
        .map(AuthFieldName::as_str)
        .collect::<BTreeSet<_>>();
    let required = method
        .credentials
        .iter()
        .filter(|field| field.required)
        .map(|field| field.name)
        .collect::<BTreeSet<_>>();
    let allowed = method
        .credentials
        .iter()
        .map(|field| field.name)
        .collect::<BTreeSet<_>>();
    if !required.is_subset(&actual) {
        return Err(ModelManagerError::MissingCredentials);
    }
    if !actual.is_subset(&allowed) {
        return Err(ModelManagerError::InvalidCredentials);
    }
    let endpoint = if let Some(record) = current
        .catalog
        .provider(&request.provider_id)
        .and_then(|entry| entry.record.as_ref())
    {
        resolved_provider_endpoint(record, recipe, &setup_values)?
    } else {
        store
            .provider(&request.provider_id)
            .map(|connection| {
                connection
                    .policy
                    .default_endpoint_identity
                    .as_str()
                    .to_owned()
            })
            .ok_or(ModelManagerError::InvalidSetup)?
    };
    let recipe_fingerprint = retained_recipe_fingerprint(recipe, request.auth_method.as_str())?;
    Ok(ConnectMutation {
        client_connect_id: request.client_connect_id,
        provider_id: request.provider_id,
        expected_catalog_revision: request.expected_catalog_revision,
        expectation: store.expectation(),
        setup_values,
        auth_method: request.auth_method,
        auth_values: request.auth_values,
        policy: StoredProviderPolicyProjection {
            catalog_revision,
            family_id: SafePolicyString::new(recipe.family.id())
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            setup_recipe: ProviderSetupRecipeId::new("family-derived-setup-v1")
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            adapter_id: SafePolicyString::new(recipe.family.id())
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            compiler_version: RecipeCompilerVersion::new(COMPILER_VERSION)
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            default_endpoint_identity: SafePolicyString::new(endpoint)
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            package_claim: SafePolicyString::new(package_claim)
                .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            source_record_digest,
            recipe_fingerprint,
            model_overrides: BTreeMap::new(),
        },
    })
}

fn normalized_setup_values(
    recipe: &SetupRecipe,
    values: &BTreeMap<SetupFieldId, SafeSetupValue>,
) -> Result<BTreeMap<SetupFieldId, SafeSetupValue>, ModelManagerError> {
    let validated = validate_setup(recipe, values).map_err(|_| ModelManagerError::InvalidSetup)?;
    validated
        .values
        .into_iter()
        .map(|(id, value)| {
            Ok((
                SetupFieldId::new(id).map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                SafeSetupValue::String(
                    BoundedSetupString::new(value)
                        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
                ),
            ))
        })
        .collect()
}

fn resolved_provider_endpoint(
    record: &crate::catalog::CatalogProviderRecord,
    recipe: &FamilyRecipe,
    setup: &BTreeMap<SetupFieldId, SafeSetupValue>,
) -> Result<String, ModelManagerError> {
    let values = setup
        .iter()
        .map(|(id, value)| {
            let value = match value {
                SafeSetupValue::String(value) => value.as_str(),
                SafeSetupValue::Code(value) => value.as_str(),
                SafeSetupValue::Integer(_) | SafeSetupValue::Bool(_) => {
                    return Err(ModelManagerError::InvalidSetup);
                }
            };
            Ok((id.as_str().to_owned(), value.to_owned()))
        })
        .collect::<Result<BTreeMap<_, _>, ModelManagerError>>()?;
    let template = record.api.as_deref().or(recipe.default_endpoint);
    if let Some(template) = template {
        // A placeholder the setup values do not fill is a missing field.
        return crate::recipes::substitute_placeholders(template, &values)
            .map(|value| value.trim_end_matches('/').to_owned())
            .ok_or(ModelManagerError::MissingSetup);
    }
    match recipe.family {
        crate::recipes::FamilyKind::Vertex | crate::recipes::FamilyKind::VertexAnthropic => {
            let project = values
                .get("project")
                .ok_or(ModelManagerError::MissingSetup)?;
            let location = values
                .get("location")
                .ok_or(ModelManagerError::MissingSetup)?;
            Ok(format!(
                "https://{location}-aiplatform.googleapis.com/v1/projects/{project}/locations/{location}"
            ))
        }
        _ => Err(ModelManagerError::InvalidSetup),
    }
}

pub(crate) fn setup_fingerprint(values: &BTreeMap<SetupFieldId, SafeSetupValue>) -> Sha256Digest {
    crate::provider_store::setup_fingerprint(values)
        .expect("normalized setup values have a canonical provider-store fingerprint")
}

/// Secret-free exact authored provider fingerprint recorded in manifests.
#[must_use]
pub fn safe_definition_fingerprint(
    provider_id: &ProviderId,
    definition: &ProviderDefinition,
) -> Sha256Digest {
    let value = match definition {
        ProviderDefinition::ModelsDev(provider) | ProviderDefinition::ChatGpt(provider) => json!({
            "provider_id": provider_id,
            "source": "models_dev",
            "base_url": provider.base_url.as_ref().map(crate::EndpointUrl::as_str),
            "setup": provider.setup,
            "auth": if provider.api_key.is_some() {
                json!({
                    "source":"api_key",
                    "method": "catalog_family_default",
                    "fields":["api_key"]
                })
            } else if let Some(auth) = &provider.auth_override {
                json!({"source":"auth_override","method":auth.method,"fields":auth.values.keys().collect::<Vec<_>>()})
            } else {
                Value::Null
            },
            "model_overrides": provider.model_overrides.iter().map(|(id, value)| (id.as_str(), json!({
                "enabled": value.enabled,
                "display_name": value.display_name,
                "defaults": value.defaults,
                "model_id": value.model_id,
                "variants": value.variants,
                "default_variant": value.default_variant,
                "adaptor_options": value.options,
                "pricing": value.pricing,
                "headers": value.headers,
            }))).collect::<BTreeMap<_, _>>(),
            "headers": provider.headers,
        }),
        ProviderDefinition::Custom(provider) => json!({
            "provider_id": provider_id,
            "source": "custom",
            "endpoint": provider.endpoint.as_str(),
            "adaptor": provider.adaptor,
            "setup": provider.setup,
            "auth": {
                "method": provider.auth.method,
                "parameters": provider.auth.parameters,
                "fields": provider.auth.values.keys().collect::<Vec<_>>(),
            },
            "headers": provider.headers,
            "models": provider.models.iter().map(|(id, value)| (id.as_str(), json!({
                "enabled": value.enabled,
                "display_name": value.display_name,
                "capabilities": value.capabilities,
                "model_id": value.model_id,
                "defaults": value.defaults,
                "options": value.options,
                "headers": value.headers,
                "variants": value.variants,
                "default_variant": value.default_variant,
            }))).collect::<BTreeMap<_, _>>(),
        }),
    };
    let mut value = value;
    let cache = match definition {
        ProviderDefinition::ModelsDev(provider) | ProviderDefinition::ChatGpt(provider) => {
            provider.cache.as_ref()
        }
        ProviderDefinition::Custom(provider) => provider.cache.as_ref(),
    };
    if let Some(cache) = cache {
        value
            .as_object_mut()
            .expect("provider fingerprint input is an object")
            .insert(
                "cache".into(),
                serde_json::to_value(cache).expect("provider cache serializes"),
            );
    }
    safe_hash("cookie-agent/authored-provider-definition/v1", &value)
}

fn no_authored_override_fingerprint() -> Sha256Digest {
    safe_hash(
        "cookie-agent/authored-provider-definition/v1",
        &"no-authored-override",
    )
}

fn safe_hash(domain: &str, value: &impl Serialize) -> Sha256Digest {
    Sha256Digest::hash(domain, value).expect("safe model state serializes")
}

fn revision<T, E>(
    domain: &str,
    value: &impl Serialize,
    constructor: impl FnOnce(String) -> Result<T, E>,
) -> Result<T, ModelManagerError> {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    hasher.update(serde_json::to_vec(value).map_err(|_| ModelManagerError::RuntimeCompileFailed)?);
    constructor(format!("sha256:{:x}", hasher.finalize()))
        .map_err(|_| ModelManagerError::RuntimeCompileFailed)
}

fn protocol_digest(value: &Sha256Digest) -> protocol::Sha256Digest {
    protocol::Sha256Digest::new(value.as_str()).expect("model digest is protocol-safe")
}

fn protocol_setup_values(
    values: &BTreeMap<SetupFieldId, SafeSetupValue>,
) -> Result<BTreeMap<SetupFieldId, protocol::SafeSetupValue>, ModelManagerError> {
    values
        .iter()
        .map(|(id, value)| {
            let value = serde_json::from_value(
                serde_json::to_value(value).map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            )
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
            Ok((id.clone(), value))
        })
        .collect()
}

fn protocol_options(
    model: &CompiledDynamicModel,
    setup: &BTreeMap<SetupFieldId, SafeSetupValue>,
) -> Result<protocol::ProviderOptions, ModelManagerError> {
    let string = |name: &str| {
        setup
            .iter()
            .find(|(id, _)| id.as_str() == name)
            .and_then(|(_, value)| match value {
                SafeSetupValue::String(value) => Some(value.as_str().to_owned()),
                SafeSetupValue::Code(value) => Some(value.as_str().to_owned()),
                SafeSetupValue::Integer(_) | SafeSetupValue::Bool(_) => None,
            })
    };
    Ok(match model.adapter {
        OvenAdapterFamily::Anthropic | OvenAdapterFamily::AnthropicCompatible => {
            protocol::ProviderOptions::Anthropic {
                api_version: model.options.api_version.clone(),
                beta: model.options.beta.clone(),
            }
        }
        OvenAdapterFamily::OpenaiChat => protocol::ProviderOptions::OpenAiChat {
            organization: model.options.organization.clone(),
            project: model.options.project.clone(),
        },
        OvenAdapterFamily::OpenaiResponses => protocol::ProviderOptions::OpenAiResponses {
            organization: model.options.organization.clone(),
            project: model.options.project.clone(),
            store: model.options.store,
        },
        OvenAdapterFamily::OpenaiCompatible => protocol::ProviderOptions::OpenAiCompatible {
            api_path: model.options.api_path.clone(),
        },
        OvenAdapterFamily::GoogleGemini => protocol::ProviderOptions::GoogleGemini {
            api_version: model.options.api_version.clone(),
        },
        OvenAdapterFamily::GoogleVertexGemini => protocol::ProviderOptions::GoogleVertexGemini {
            project: string("project").ok_or(ModelManagerError::RuntimeCompileFailed)?,
            location: string("location").ok_or(ModelManagerError::RuntimeCompileFailed)?,
        },
        OvenAdapterFamily::AwsBedrockConverse => protocol::ProviderOptions::AwsBedrockConverse {
            region: string("region").ok_or(ModelManagerError::RuntimeCompileFailed)?,
        },
        OvenAdapterFamily::AzureOpenaiChat => protocol::ProviderOptions::AzureOpenAiChat {
            deployment: model.wire_model_id.as_str().to_owned(),
            api_version: string("api_version").unwrap_or_else(|| "v1".to_owned()),
        },
        OvenAdapterFamily::AzureOpenaiResponses => {
            protocol::ProviderOptions::AzureOpenAiResponses {
                deployment: model.wire_model_id.as_str().to_owned(),
                api_version: string("api_version").unwrap_or_else(|| "v1".to_owned()),
            }
        }
        OvenAdapterFamily::CohereV2Chat => protocol::ProviderOptions::CohereV2Chat {
            api_version: model.options.api_version.clone(),
        },
    })
}

fn frozen_defaults(
    value: &crate::ResolvedRequestDefaults,
) -> Result<FrozenResolvedRequestDefaults, ModelManagerError> {
    let temperature = value
        .request
        .temperature
        .map(|value| NormalizedDecimal::from_f32(value.get()))
        .transpose()
        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
    let top_p = value
        .request
        .top_p
        .map(|value| NormalizedDecimal::from_f32(value.get()))
        .transpose()
        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
    let tool_choice = value
        .request
        .tool_choice
        .as_ref()
        .map(|choice| {
            serde_json::from_value(
                serde_json::to_value(choice)
                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            )
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)
        })
        .transpose()?;
    let reasoning = value
        .reasoning
        .as_ref()
        .map(|reasoning| {
            serde_json::from_value(
                serde_json::to_value(reasoning)
                    .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
            )
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)
        })
        .transpose()?;
    let frozen = FrozenResolvedRequestDefaults {
        request: protocol::FrozenRequestDefaults {
            temperature,
            top_p,
            max_output_tokens: value.request.max_output_tokens,
            stop: value.request.stop.clone(),
            seed: value.request.seed,
            tool_choice,
        },
        reasoning,
    };
    frozen
        .validate()
        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
    Ok(frozen)
}

fn safe_descriptor(
    provider_id: &ProviderId,
    model: &CompiledDynamicModel,
) -> Result<LanguageModelDescriptor, ModelManagerError> {
    LanguageModelDescriptor::new(
        ModelIdentity::new(
            OvenProviderId::new(provider_id.as_str()),
            ModelId::new(model.id.as_str()),
        )
        .map_err(|_| ModelManagerError::RuntimeCompileFailed)?,
        AdapterId::new(model.adapter_id.clone()),
        oven_capabilities(&model.capabilities, model.adapter)?,
    )
    .map(|descriptor| {
        let mut metadata = BTreeMap::from([
            (
                "cookie_agent.wire_model_id".into(),
                Value::String(model.wire_model_id.as_str().into()),
            ),
            (
                "cookie_agent.wire_provider_id".into(),
                Value::String(
                    crate::compiler::executable_provider_id(
                        provider_id.as_str(),
                        model.adapter,
                        model.custom,
                    )
                    .into(),
                ),
            ),
        ]);
        // Only a deferring model records its support, so every other
        // descriptor, and its fingerprints, stays as it was.
        if model.capabilities.deferred_tools.defers() {
            metadata.insert(
                crate::DeferredToolsSupport::METADATA_KEY.into(),
                Value::String(model.capabilities.deferred_tools.as_str().into()),
            );
        }
        descriptor.with_provider_metadata(metadata)
    })
    .map_err(|_| ModelManagerError::RuntimeCompileFailed)
}

fn oven_capabilities(
    value: &crate::ModelCapabilities,
    adapter: OvenAdapterFamily,
) -> Result<OvenCapabilities, ModelManagerError> {
    let mut features = Capability::MAX_OUTPUT_TOKENS;
    if value.tool_calling {
        features |= Capability::TOOL_CALLING;
    }
    if value.parallel_tool_calls {
        features |= Capability::PARALLEL_TOOLS;
    }
    if value.structured_output {
        features |= Capability::STRUCTURED_OUTPUT;
    }
    if value.reasoning {
        features |= Capability::REASONING;
    }
    if value.temperature {
        features |= Capability::TEMPERATURE;
    }
    if value.top_p {
        features |= Capability::TOP_P;
    }
    if matches!(
        adapter,
        OvenAdapterFamily::Anthropic
            | OvenAdapterFamily::AnthropicCompatible
            | OvenAdapterFamily::GoogleGemini
            | OvenAdapterFamily::GoogleVertexGemini
            | OvenAdapterFamily::AwsBedrockConverse
    ) {
        features |= Capability::PROMPT_CACHING;
    }
    let modality = |value: &crate::Modality| match value {
        crate::Modality::Text => OvenModality::text(),
        crate::Modality::Image => OvenModality::image(),
        crate::Modality::Audio => OvenModality::audio(),
        crate::Modality::Pdf => OvenModality::pdf(),
        crate::Modality::Video => OvenModality::video(),
    };
    let media = value
        .media
        .iter()
        .map(|(kind, support)| {
            let modality = modality(&match kind {
                crate::MediaKind::Image => crate::Modality::Image,
                crate::MediaKind::Audio => crate::Modality::Audio,
                crate::MediaKind::Pdf => crate::Modality::Pdf,
                crate::MediaKind::Video => crate::Modality::Video,
            });
            let support = MediaInputSupport::new(
                support
                    .mime_types
                    .iter()
                    .map(|mime| mime.as_str().to_owned()),
                MediaSourceSupport::INLINE_BYTES,
            )
            .map_err(|_| ModelManagerError::RuntimeCompileFailed)?;
            Ok((modality, support))
        })
        .collect::<Result<BTreeMap<_, _>, ModelManagerError>>()?;
    Ok(OvenCapabilities {
        features,
        limits: ModelLimits::new(
            Some(value.context_tokens),
            value.input_tokens,
            Some(value.output_tokens),
        ),
        modalities: Modalities::new(
            value.input.iter().map(modality),
            value.output.iter().map(modality),
        ),
        media: MediaCapabilities { input: media },
        cancellation: match value.cancellation {
            crate::CancellationCapability::LocalOnly => OvenCancellation::LocalOnly,
            crate::CancellationCapability::Provider => OvenCancellation::RemoteBestEffort,
        },
        compaction: match value.compaction {
            crate::CompactionCapability::Unsupported => OvenCompaction::Unsupported,
            crate::CompactionCapability::Native => OvenCompaction::Native,
        },
        // Oven encodes an attempted model's deferral as it does a verified
        // one's; only the engine tells them apart, by the descriptor.
        deferred_tools: if value.deferred_tools.defers() {
            oven_sdk::DeferredToolsCapability::Native
        } else {
            oven_sdk::DeferredToolsCapability::Unsupported
        },
        replay: ReplayDeclaration {
            policy: if value.native_replay == crate::ReplayCapability::Unsupported {
                ReplayPolicy::Never
            } else {
                ReplayPolicy::IfValid
            },
            capability: match value.native_replay {
                crate::ReplayCapability::Unsupported => OvenReplay::Unsupported,
                crate::ReplayCapability::Optional => OvenReplay::Optional,
                crate::ReplayCapability::Required => OvenReplay::Required,
            },
            reasoning: value.reasoning
                && adapter != OvenAdapterFamily::AzureOpenaiChat
                && value.native_replay != crate::ReplayCapability::Unsupported,
            reasoning_binding: match value.reasoning_binding {
                crate::ReasoningBinding::None => oven_sdk::ReasoningBinding::None,
                crate::ReasoningBinding::Prefix => oven_sdk::ReasoningBinding::Prefix,
            },
        },
    })
}

/// `request` with the OpenAI Responses option `key` set to `value`.
fn with_responses_option(mut request: Request, key: &str, value: serde_json::Value) -> Request {
    let openai = request
        .provider_options
        .entry("openai".to_owned())
        .or_insert_with(|| serde_json::json!({}));
    if let Some(openai) = openai.as_object_mut() {
        let responses = openai
            .entry("responses".to_owned())
            .or_insert_with(|| serde_json::json!({}));
        if let Some(responses) = responses.as_object_mut() {
            responses.insert(key.to_owned(), value);
        }
    }
    request
}

#[cfg(test)]
mod cache_strategy_tests;

fn mutation_provider(mutation: &ProviderStoreMutation) -> &ProviderId {
    match mutation {
        ProviderStoreMutation::Connect {
            durable_connection, ..
        } => &durable_connection.provider_id,
        ProviderStoreMutation::Disconnect { provider_id, .. } => provider_id,
    }
}

/// Maps a failed commit to a manager error. A lost commit-time compare-and-swap
/// is a distinct retryable outcome; the client layer resubmits the identical
/// request (same id) exactly once. The manager never replays it internally.
fn map_commit_error(error: ProviderStoreError) -> ModelManagerError {
    match error {
        ProviderStoreError::Stale => ModelManagerError::Contention,
        error => ModelManagerError::ProviderStore(error),
    }
}

fn effective_auth_for(
    runtime: &CompiledModelRuntime,
    provider_id: &ProviderId,
) -> EffectiveCredentialSource {
    runtime
        .providers
        .iter()
        .find(|provider| &provider.id == provider_id)
        .map_or(EffectiveCredentialSource::Unavailable, |provider| {
            provider.effective_auth
        })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Debug, Error)]
pub enum ModelManagerError {
    #[error("unknown_provider")]
    UnknownProvider,
    #[error("unsupported_provider")]
    UnsupportedProvider,
    #[error("removed_without_retained_recipe_match")]
    RemovedWithoutRetainedRecipeMatch,
    #[error("custom_provider_not_store_backed")]
    CustomProviderNotStoreBacked,
    #[error("invalid_setup")]
    InvalidSetup,
    #[error("missing_setup")]
    MissingSetup,
    #[error("unsupported_auth_method")]
    UnsupportedAuthMethod,
    #[error("invalid_credentials")]
    InvalidCredentials,
    #[error("missing_credentials")]
    MissingCredentials,
    #[error("runtime_compile_failed")]
    RuntimeCompileFailed,
    #[error("unknown_model")]
    UnknownModel(ModelKey),
    #[error("unknown_variant")]
    UnknownVariant(ModelSelection),
    #[error("model_unavailable")]
    ModelUnavailable(ModelKey),
    #[error("duplicate model `{0}`")]
    DuplicateModel(ModelKey),
    #[error("dynamic model compilation failed: {0}")]
    DynamicCompile(DynamicCompileError),
    #[error("invalid cache config for provider `{provider}`: {reason}")]
    ProviderCache {
        provider: ProviderId,
        reason: String,
    },
    #[error("runtime_compile_failed")]
    ExecutableBuild(#[from] ModelBuildError),
    #[error("provider_store_reload_failed")]
    ProviderStore(#[from] ProviderStoreError),
    #[error("provider store contention")]
    Contention,
    #[error("model manifest construction failed")]
    Manifest(#[from] crate::manifests::ManifestError),
}

// Display includes the diagnostic already. Making it the source as well
// would repeat it when printing the error chain.
impl From<DynamicCompileError> for ModelManagerError {
    fn from(error: DynamicCompileError) -> Self {
        Self::DynamicCompile(error)
    }
}
