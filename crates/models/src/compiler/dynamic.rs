use std::collections::{BTreeMap, BTreeSet};

use cookie_agent_identity::{ProviderId, ProviderModelId, VariantId};
use serde::Serialize;

use crate::{
    HeaderName, ModelCapabilities, ProviderOptions, SafeStaticHeaderValue, Sha256Digest,
    adapters::{
        OvenAdapterFamily, custom_setup_recipe, validate_capability_ceiling,
        validate_custom_endpoint, validate_managed_base_url, wire_adapter_for_custom,
    },
    authoring::{
        AuthDefinition, CustomProvider, ManagedModelOverride, ModelsDevProvider, RequestDefaults,
        validate_header_limits, validate_header_ownership,
    },
    catalog::{CatalogModelRecord, CatalogProviderRecord},
    compiler::{
        executable::{
            CompatibleThinkingToggle, bedrock_anthropic_thinking, compatible_thinking_toggle,
        },
        fingerprint::fingerprint,
        projection::{capabilities_from_catalog, validate_capability_shape, validate_defaults},
        variants::{CompiledVariantOrigin, custom_variants, managed_variants},
    },
    recipes::{
        COMPILER_VERSION, FamilyKind, FamilyRecipe, FamilyRecipeRegistry, ValidatedSetup,
        auth_method, family_registry, placeholders, resolve_model, substitute_placeholders,
        validate_auth_definition, validate_setup,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthSourceCategory {
    AuthoredApiKey,
    AuthoredOverride,
    AuthoredCustom,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CompiledAuthShape {
    pub method: String,
    pub safe_parameters: BTreeMap<String, String>,
    pub credential_fields: Vec<String>,
    pub owned_headers: Vec<String>,
    pub source: AuthSourceCategory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompiledModelStatus {
    Available,
    CredentialsUnavailable,
    SetupUnavailable,
}

/// A composed set of static headers. Most models and variants compose the
/// same one, the global headers, and thousands of them share it.
pub type SharedHeaders = std::sync::Arc<BTreeMap<HeaderName, SafeStaticHeaderValue>>;

#[derive(Clone, Debug, Serialize)]
pub struct CompiledDynamicModel {
    /// Whether this model comes from an authored custom provider
    /// (`source = "custom"`). Replay identity is attributed per provider for
    /// custom Responses providers so separate gateways never share history.
    pub custom: bool,
    pub id: ProviderModelId,
    pub wire_model_id: crate::authoring::WireModelId,
    pub display_name: String,
    pub family_id: String,
    pub effective_npm: String,
    pub adapter_id: String,
    pub resolved_shape: String,
    pub reasoning_field: String,
    /// Documented thinking on/off request field of a managed OpenAI-compatible
    /// Chat provider; `None` when reasoning cannot be toggled on the wire.
    pub thinking_toggle: Option<CompatibleThinkingToggle>,
    pub adapter: OvenAdapterFamily,
    pub endpoint: Option<String>,
    pub setup: Option<ValidatedSetup>,
    pub auth: CompiledAuthShape,
    pub capabilities: ModelCapabilities,
    pub replay_declaration: Option<crate::ReplayCapability>,
    /// Whether the model's configuration leaves native compaction on, for
    /// the adapters that have it; a variant that switches endpoint takes
    /// native compaction from this and its own adapter.
    pub native_compaction_allowed: bool,
    /// Whether OpenAI Responses requests ask for server-side compaction in
    /// the stream: the built-in ChatGPT provider by default, or
    /// `compaction = "in-stream"`. Variants that leave Responses lose it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_stream_compaction: bool,
    /// The configured `deferred_tools`, or `native` from models.dev's
    /// `dynamically_loaded_tools`; a variant that switches endpoint decides
    /// deferral from this and its own adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_tools_setting: Option<crate::DeferredToolsSetting>,
    /// The configured `reasoning_binding`; a variant that switches endpoint
    /// decides the binding from this and its own adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_binding_setting: Option<crate::ReasoningBinding>,
    pub defaults: RequestDefaults,
    pub options: ProviderOptions,
    pub headers: SharedHeaders,
    #[serde(skip)]
    pub cost: Option<crate::catalog::CatalogModelCost>,
    pub variants: super::variants::CompiledVariantMap,
    pub variant_order: Vec<VariantId>,
    pub default_variant: Option<VariantId>,
    pub status: CompiledModelStatus,
    pub behavior_fingerprint: Sha256Digest,
}

impl CompiledDynamicModel {
    pub(crate) fn selected(
        &self,
        options: &ProviderOptions,
        model_id: Option<&crate::authoring::WireModelId>,
    ) -> Result<Self, DynamicCompileError> {
        let mut selected = self.clone();
        if let Some(model_id) = model_id {
            selected.wire_model_id = model_id.clone();
        }
        let compatible = self.adapter_id.starts_with("oven.openai-compatible.");
        let family = if compatible {
            OvenAdapterFamily::OpenaiCompatible
        } else {
            self.adapter
        };
        selected.adapter = if options.request_endpoint.is_none() {
            self.adapter
        } else {
            family.with_endpoint(options.request_endpoint)?
        };
        selected.resolved_shape = if matches!(
            selected.adapter,
            OvenAdapterFamily::OpenaiResponses | OvenAdapterFamily::AzureOpenaiResponses
        ) {
            "responses"
        } else {
            "chat"
        }
        .into();
        selected.adapter_id = if compatible {
            self.adapter_id.replacen(
                if self.adapter == OvenAdapterFamily::OpenaiResponses {
                    ".responses"
                } else {
                    ".chat"
                },
                if selected.adapter == OvenAdapterFamily::OpenaiResponses {
                    ".responses"
                } else {
                    ".chat"
                },
                1,
            )
        } else if selected.adapter == self.adapter {
            self.adapter_id.clone()
        } else {
            selected.adapter.protocol_recipe().into()
        };
        selected.options = options.clone();
        selected.in_stream_compaction =
            self.in_stream_compaction && selected.adapter == OvenAdapterFamily::OpenaiResponses;
        selected.capabilities.compaction = native_compaction_capability(
            selected.adapter,
            self.native_compaction_allowed,
            self.setup.as_ref(),
        );
        selected.capabilities.deferred_tools = if loads_deferred_tools(selected.adapter) {
            deferred_tools_support(
                selected.adapter,
                &selected.adapter_id,
                self.deferred_tools_setting,
                self.custom,
                selected.endpoint.as_deref(),
                selected.wire_model_id.as_str(),
            )
        } else {
            crate::DeferredToolsSupport::Unsupported
        };
        selected.capabilities.native_replay = self.replay_declaration.unwrap_or_else(|| {
            automatic_replay(
                selected.adapter,
                selected.capabilities.reasoning,
                &selected.wire_model_id,
            )
        });
        selected.capabilities.reasoning_binding =
            self.reasoning_binding_setting.unwrap_or_else(|| {
                automatic_reasoning_binding(
                    selected.adapter,
                    selected.capabilities.reasoning,
                    &selected.wire_model_id,
                )
            });
        Ok(selected)
    }

    fn validate_settings(&self) -> Result<(), DynamicCompileError> {
        let compatible_accounts = self.adapter_id.starts_with("oven.openai-compatible.")
            || self.auth.method == "no-auth-v1"
                && self.adapter == OvenAdapterFamily::OpenaiResponses;
        if compatible_accounts
            && (self.options.organization.is_some() || self.options.project.is_some())
        {
            return Err(DynamicCompileError::EndpointSelection("organization/project adaptor_options require official OpenAI authentication, not compatible or unauthenticated Responses".into()));
        }
        if self.options.store == Some(true) {
            return Err(DynamicCompileError::EndpointSelection("adaptor_options.store = true is unsupported: the integrated Responses encoder uses stateless store = false requests".into()));
        }
        let validate = |selected: &Self,
                        defaults: &RequestDefaults,
                        reasoning: Option<&crate::ReasoningBehavior>| {
            validate_capability_shape(&selected.capabilities)
                && validate_capability_ceiling(selected.adapter, &selected.capabilities).is_ok()
                && validate_defaults(defaults, &selected.capabilities)
                && validate_custom_options(&selected.options, selected.adapter)
                && (reasoning.is_none() || selected.capabilities.reasoning)
                && reasoning_supported(reasoning, selected.adapter, selected.thinking_toggle)
        };
        if !validate(self, &self.defaults, None) {
            return Err(DynamicCompileError::CustomModel);
        }
        for variant in self.variants.values() {
            let selected = self.selected(&variant.options, variant.model_id.as_ref())?;
            if compatible_accounts
                && (selected.options.organization.is_some() || selected.options.project.is_some())
            {
                return Err(DynamicCompileError::EndpointSelection(format!(
                    "variant `{}`: organization/project adaptor_options require official OpenAI authentication",
                    variant.id
                )));
            }
            if selected.options.store == Some(true) {
                return Err(DynamicCompileError::EndpointSelection(format!(
                    "variant `{}`: adaptor_options.store = true is unsupported by the stateless Responses encoder",
                    variant.id
                )));
            }
            if !validate(&selected, &variant.defaults, variant.reasoning.as_ref()) {
                return Err(DynamicCompileError::Variant);
            }
        }
        Ok(())
    }
}

/// Claude thinking on Bedrock must replay its signed reasoning like the
/// Anthropic families do; every other family keeps the adapter default.
fn automatic_replay(
    adapter: OvenAdapterFamily,
    reasoning: bool,
    wire_model_id: &crate::authoring::WireModelId,
) -> crate::ReplayCapability {
    if reasoning && bedrock_anthropic_thinking(adapter, wire_model_id.as_str()) {
        crate::ReplayCapability::Required
    } else {
        adapter.automatic_replay(reasoning)
    }
}

/// Whether a model binds its replayed reasoning to the request prefix
/// (`docs/site/specs/frozen-context.md`, section 3): a reasoning Claude model
/// on an Anthropic, Anthropic-compatible, or Bedrock adaptor does, wherever
/// its endpoint is, since a gateway in front of Anthropic forwards the check.
/// Every other model, including other models on Anthropic-compatible
/// endpoints, does not.
fn automatic_reasoning_binding(
    adapter: OvenAdapterFamily,
    reasoning: bool,
    wire_model_id: &crate::authoring::WireModelId,
) -> crate::ReasoningBinding {
    let wire = wire_model_id.as_str().to_ascii_lowercase();
    let claude = wire.starts_with("claude-") || wire.contains("anthropic.claude-");
    if reasoning
        && claude
        && matches!(
            adapter,
            OvenAdapterFamily::Anthropic
                | OvenAdapterFamily::AnthropicCompatible
                | OvenAdapterFamily::AwsBedrockConverse
        )
    {
        crate::ReasoningBinding::Prefix
    } else {
        crate::ReasoningBinding::None
    }
}

pub(crate) fn provider_wire_model_id(
    id: &ProviderModelId,
    adapter: OvenAdapterFamily,
    setup: Option<&ValidatedSetup>,
) -> Result<crate::authoring::WireModelId, DynamicCompileError> {
    let wire = if matches!(
        adapter,
        OvenAdapterFamily::AzureOpenaiChat | OvenAdapterFamily::AzureOpenaiResponses
    ) {
        setup
            .and_then(|setup| setup.values.get("deployment"))
            .map_or(id.as_str(), String::as_str)
    } else {
        id.as_str()
    };
    crate::authoring::WireModelId::new(wire)
        .map_err(|reason| DynamicCompileError::EndpointSelection(reason.into()))
}

/// Why a catalog model row compiled to no usable model.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedModelKind {
    /// The catalog parser quarantined the model record; `reason` is its code.
    Quarantined,
    /// The record parsed but the compiler cannot drive it.
    Unsupported,
}

/// Reason recorded for a model that cannot call tools. Every cookie-agent run
/// can publish tools, so such models are unsupported rather than selectable.
pub const NO_TOOL_CALLING_REASON: &str = "no tool calling";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct UnsupportedModel {
    pub id: ProviderModelId,
    pub kind: UnsupportedModelKind,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompiledDynamicProvider {
    pub id: ProviderId,
    pub models: BTreeMap<ProviderModelId, CompiledDynamicModel>,
    pub unsupported_models: Vec<UnsupportedModel>,
    pub fingerprint: Sha256Digest,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DynamicCompileError {
    #[error("no_known_protocol_family")]
    UnsupportedProvider,
    #[error(
        "unknown_model_override: provider `{provider}` has no model `{model}`; remove its override from config.toml{hint}",
        hint = if provider.as_str() == crate::chatgpt::PROVIDER_ID {
            ", sign in to ChatGPT and use a model listed for this account"
        } else {
            " and check the provider's model list"
        }
    )]
    UnknownModelOverride {
        provider: ProviderId,
        model: ProviderModelId,
    },
    #[error("invalid_setup")]
    Setup,
    #[error("invalid_endpoint")]
    Endpoint,
    #[error("{0}")]
    EndpointSelection(String),
    #[error("invalid_auth")]
    Auth,
    #[error("authored_base_url_requires_auth")]
    BaseUrlWithoutAuth,
    #[error("unsupported_adaptor")]
    UnsupportedAdapter,
    #[error("{0}")]
    StaticHeaders(#[source] crate::authoring::AuthoringError),
    #[error(
        "invalid model settings: check generation_options/adaptor_options against the selected endpoint and capabilities; tool_calling = false requires parallel_tool_calls = false"
    )]
    CustomModel,
    #[error(
        "invalid variant: check inherited settings against the selected endpoint, enabled = false conflicts, and default_variant"
    )]
    Variant,
    #[error("invalid cache config: {0}")]
    Cache(String),
    #[error(
        "temperature and top_p are unavailable: Cookie agent sends Anthropic API version 2026-10-21 to this provider, which rejects them; declare capabilities temperature = false and top_p = false and remove them from generation_options (a custom provider can use the `anthropic-compatible` adaptor, which sends 2023-06-01)"
    )]
    AnthropicSampling,
}

#[derive(Clone, Copy, Debug)]
pub struct DynamicCompiler {
    registry: FamilyRecipeRegistry,
}

impl Default for DynamicCompiler {
    fn default() -> Self {
        Self::family_registry()
    }
}

impl DynamicCompiler {
    #[must_use]
    pub const fn family_registry() -> Self {
        Self {
            registry: family_registry(),
        }
    }

    pub fn compile_managed(
        &self,
        catalog_revision: &str,
        record: &CatalogProviderRecord,
        authored: Option<&ModelsDevProvider>,
    ) -> Result<CompiledDynamicProvider, DynamicCompileError> {
        self.compile_managed_with_headers(catalog_revision, record, authored, &BTreeMap::new())
    }

    pub fn compile_managed_with_headers(
        &self,
        catalog_revision: &str,
        record: &CatalogProviderRecord,
        authored: Option<&ModelsDevProvider>,
        global_headers: &BTreeMap<HeaderName, SafeStaticHeaderValue>,
    ) -> Result<CompiledDynamicProvider, DynamicCompileError> {
        let global_headers = &global_header_base(global_headers)?;
        let family = self
            .registry
            .classify(record)
            .ok_or(DynamicCompileError::UnsupportedProvider)?;
        validate_managed_cache(record, authored, family)?;
        if let Some(authored) = authored
            && let Some(base_url) = authored.base_url.as_ref()
        {
            validate_managed_base_url(
                crate::recipes::EndpointPolicy::DefaultWithAuthoredHttpsOverride {
                    default: "https://invalid.example",
                },
                Some(base_url),
            )
            .map_err(|_| DynamicCompileError::Endpoint)?;
        }
        if authored.is_some_and(|value| {
            value
                .base_url
                .as_ref()
                .is_some_and(|url| !crate::adapters::is_loopback_url(url.as_str()))
                && value.api_key.is_none()
                && value.auth_override.is_none()
        }) {
            return Err(DynamicCompileError::BaseUrlWithoutAuth);
        }
        if let Some(authored) = authored {
            for id in authored.model_overrides.keys() {
                if !record.models.contains_key(id) {
                    return Err(DynamicCompileError::UnknownModelOverride {
                        provider: record.id.clone(),
                        model: id.clone(),
                    });
                }
            }
        }
        let mut models = BTreeMap::new();
        let mut unsupported_models = Vec::new();
        for (table_id, entry) in &record.models {
            let Some(model) = entry.record.as_ref() else {
                unsupported_models.push(UnsupportedModel {
                    id: table_id.clone(),
                    kind: UnsupportedModelKind::Quarantined,
                    reason: entry
                        .quarantine
                        .as_ref()
                        .map_or(
                            "invalid_catalog_model_record",
                            crate::catalog::CatalogQuarantineReason::code,
                        )
                        .to_owned(),
                });
                continue;
            };
            if model.status == crate::catalog::CatalogModelStatus::Deprecated
                || !model.modalities.output.iter().any(|value| value == "text")
            {
                continue;
            }
            let override_ = authored.and_then(|value| value.model_overrides.get(table_id));
            if override_.and_then(|value| value.enabled) == Some(false) {
                continue;
            }
            if !model.tool_call {
                unsupported_models.push(UnsupportedModel {
                    id: table_id.clone(),
                    kind: UnsupportedModelKind::Unsupported,
                    reason: NO_TOOL_CALLING_REASON.to_owned(),
                });
                continue;
            }
            let mut resolved = match resolve_model(record, model, None, None) {
                Ok(resolved) => resolved,
                Err(error) => {
                    unsupported_models.push(UnsupportedModel {
                        id: table_id.clone(),
                        kind: UnsupportedModelKind::Unsupported,
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            if let Some(base_url) = authored.and_then(|value| value.base_url.as_ref()) {
                resolved.endpoint_template = Some(authored_model_endpoint(
                    base_url.as_str(),
                    record.api.as_deref(),
                    model
                        .provider
                        .as_ref()
                        .and_then(|value| value.api.as_deref()),
                ));
            }
            match self.compile_managed_model(
                catalog_revision,
                &record.id,
                model,
                family,
                &resolved,
                authored,
                override_,
                global_headers,
            ) {
                Ok(compiled) => {
                    models.insert(table_id.clone(), compiled);
                }
                Err(ModelLocalError::Unsupported(reason)) => {
                    unsupported_models.push(UnsupportedModel {
                        id: table_id.clone(),
                        kind: UnsupportedModelKind::Unsupported,
                        reason,
                    });
                }
                Err(ModelLocalError::Provider(error)) => return Err(error),
            }
        }
        unsupported_models.sort_by(|left, right| left.id.cmp(&right.id));
        let provider_fingerprint = fingerprint(
            "cookie-agent/dynamic-provider/v1",
            &(
                self.registry.revision(),
                COMPILER_VERSION,
                catalog_revision,
                &record.id,
                models
                    .iter()
                    .map(|(id, model)| (id, &model.behavior_fingerprint))
                    .collect::<Vec<_>>(),
                &unsupported_models,
            ),
        );
        Ok(CompiledDynamicProvider {
            id: record.id.clone(),
            models,
            unsupported_models,
            fingerprint: provider_fingerprint,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_managed_model(
        &self,
        catalog_revision: &str,
        provider_id: &ProviderId,
        model: &CatalogModelRecord,
        provider_family: &'static FamilyRecipe,
        resolved: &crate::recipes::ResolvedFamilyModel,
        authored: Option<&ModelsDevProvider>,
        override_: Option<&ManagedModelOverride>,
        global_headers: &SharedHeaders,
    ) -> Result<CompiledDynamicModel, ModelLocalError> {
        let options =
            override_.map_or_else(ProviderOptions::default, |value| value.options.resolve());
        let chatgpt = resolved.recipe.family == FamilyKind::ChatGpt;
        if chatgpt && options.request_endpoint.is_some() {
            return Err(ModelLocalError::Provider(
                DynamicCompileError::EndpointSelection(
                    "ChatGPT models are served only through Responses; omit request_endpoint"
                        .into(),
                ),
            ));
        }
        let endpoint_family = if resolved.recipe.family == FamilyKind::OpenAiCompatibleChat {
            OvenAdapterFamily::OpenaiCompatible
        } else {
            resolved.adapter
        };
        let adapter = if options.request_endpoint.is_none() {
            resolved.adapter
        } else {
            endpoint_family
                .with_endpoint(options.request_endpoint)
                .map_err(ModelLocalError::Provider)?
        };
        let adapter_id = match adapter {
            _ if resolved.recipe.family == FamilyKind::OpenAiCompatibleChat => {
                format!(
                    "oven.openai-compatible.{}.{}",
                    if adapter == OvenAdapterFamily::OpenaiResponses {
                        "responses"
                    } else {
                        "chat"
                    },
                    provider_id.as_str()
                )
            }
            OvenAdapterFamily::AnthropicCompatible => {
                format!(
                    "oven.anthropic-compatible.messages.{}",
                    provider_id.as_str()
                )
            }
            // Token sharing is OpenAI's route, but with its own wire profile,
            // account-scoped replay, and refreshing auth: a caller-named
            // compatible adapter rather than the official one.
            OvenAdapterFamily::OpenaiResponses if chatgpt => {
                format!("oven.openai-compatible.responses.{}", provider_id.as_str())
            }
            _ => adapter.protocol_recipe().to_owned(),
        };
        let mut capabilities = capabilities_from_catalog(model, adapter).map_err(|_| {
            ModelLocalError::Unsupported("unsupported_model_capabilities".to_owned())
        })?;
        if crate::adapters::uses_anthropic_api_2026_10_21(adapter, provider_id.as_str(), false) {
            capabilities.temperature = false;
            capabilities.top_p = false;
            if override_.is_some_and(|value| {
                value.defaults.sets_sampling()
                    || value.variants.values().any(|variant| {
                        variant
                            .generation_options
                            .as_ref()
                            .is_some_and(crate::authoring::PartialRequestDefaults::sets_sampling)
                    })
            }) {
                return Err(ModelLocalError::Provider(
                    DynamicCompileError::AnthropicSampling,
                ));
            }
        }
        if !validate_capability_shape(&capabilities)
            || validate_capability_ceiling(adapter, &capabilities).is_err()
        {
            return Err(if override_.is_some() {
                ModelLocalError::Provider(DynamicCompileError::CustomModel)
            } else {
                ModelLocalError::Unsupported("unsupported_model_capabilities".to_owned())
            });
        }
        let (setup, endpoint) = resolved_managed_setup_and_endpoint(
            provider_family,
            resolved.recipe.family,
            resolved.endpoint_template.as_deref(),
            authored,
        )?;
        let wire_model_id = override_
            .and_then(|value| value.model_id.clone())
            .map_or_else(
                || provider_wire_model_id(&model.id, adapter, setup.as_ref()),
                Ok,
            )
            .map_err(ModelLocalError::Provider)?;
        capabilities.native_replay =
            automatic_replay(adapter, capabilities.reasoning, &wire_model_id);
        let reasoning_binding_setting = override_.and_then(|value| value.reasoning_binding);
        capabilities.reasoning_binding = reasoning_binding_setting.unwrap_or_else(|| {
            automatic_reasoning_binding(adapter, capabilities.reasoning, &wire_model_id)
        });
        // Token sharing refuses the standalone `/responses/compact` but
        // compacts in the stream.
        let compaction_setting = override_.map(|value| value.compaction);
        let in_stream_compaction = match compaction_setting {
            Some(crate::NativeCompactionConfig::InStream) => true,
            Some(crate::NativeCompactionConfig::Unsupported) => false,
            _ => chatgpt,
        };
        if in_stream_compaction && adapter != OvenAdapterFamily::OpenaiResponses {
            return Err(ModelLocalError::Provider(
                DynamicCompileError::EndpointSelection(
                    "compaction = \"in-stream\" needs an OpenAI Responses model".into(),
                ),
            ));
        }
        let native_compaction_allowed = !chatgpt
            && !in_stream_compaction
            && override_.is_none_or(|value| value.compaction.allows_native());
        capabilities.compaction =
            native_compaction_capability(adapter, native_compaction_allowed, setup.as_ref());
        let override_deferred_tools = override_.and_then(|value| value.deferred_tools);
        // Token sharing loads deferred tools through `additional_tools` items,
        // verified on the live route.
        let deferred_tools_setting = override_deferred_tools.or_else(|| {
            (chatgpt || model.dynamically_loaded_tools == Some(true))
                .then_some(crate::DeferredToolsSetting::Native)
        });
        capabilities.deferred_tools = if loads_deferred_tools(adapter) {
            deferred_tools_support(
                adapter,
                &adapter_id,
                deferred_tools_setting,
                false,
                endpoint.as_deref(),
                wire_model_id.as_str(),
            )
        } else if override_deferred_tools == Some(crate::DeferredToolsSetting::Native) {
            return Err(ModelLocalError::Provider(DynamicCompileError::CustomModel));
        } else {
            crate::DeferredToolsSupport::Unsupported
        };
        let required_auth_method = match adapter {
            OvenAdapterFamily::AwsBedrockConverse => Some("aws-sigv4-credentials-v1"),
            OvenAdapterFamily::OpenaiResponses if resolved.recipe.family == FamilyKind::Bedrock => {
                Some("bearer-api-key-v1")
            }
            _ => None,
        };
        let auth = managed_auth(
            provider_family,
            resolved.recipe,
            required_auth_method,
            authored,
        )?;
        // Catalog models carry no output default: requests send the model's output limit
        // unless an override or agent cap sets one.
        let mut defaults = RequestDefaults::default();
        if let Some(override_) = override_ {
            override_.defaults.apply(&mut defaults);
        }
        if !validate_defaults(&defaults, &capabilities) {
            return Err(if override_.is_some() {
                ModelLocalError::Provider(DynamicCompileError::CustomModel)
            } else {
                ModelLocalError::Unsupported("unsupported_model_capabilities".to_owned())
            });
        }
        let thinking_toggle = (adapter == OvenAdapterFamily::OpenaiCompatible)
            .then(|| compatible_thinking_toggle(provider_id.as_str()))
            .flatten();
        let (mut variants, mut variant_order, default_variant) = managed_variants(
            &model.reasoning_options,
            model.limits.output,
            |reasoning| reasoning_supported(Some(reasoning), adapter, thinking_toggle),
            override_,
            &defaults,
            &options,
        )
        .map_err(|_| {
            if override_.is_some() {
                ModelLocalError::Provider(DynamicCompileError::Variant)
            } else {
                ModelLocalError::Unsupported("unsupported_protocol_feature".to_owned())
            }
        })?;
        // Kimi Code documents `reasoning_effort: "none"` as its thinking switch,
        // so its generated `off` is that effort level.
        if thinking_toggle == Some(CompatibleThinkingToggle::ReasoningEffortNone) {
            for variant in variants.values_mut() {
                if variant.origin != CompiledVariantOrigin::Authored
                    && variant.reasoning
                        == Some(crate::ReasoningBehavior::Toggle { enabled: false })
                {
                    variant.reasoning = Some(crate::ReasoningBehavior::Effort {
                        value: crate::ReasoningEffort::None,
                    });
                }
            }
        }
        // Catalog reasoning controls can exceed the selected wire protocol.
        // Keep supported generated choices without losing the whole model.
        // Explicit model overrides remain strict and must disable or replace
        // incompatible variants themselves.
        if override_.is_none() {
            variants.retain(|_, variant| {
                reasoning_supported(variant.reasoning.as_ref(), adapter, thinking_toggle)
            });
            variant_order.retain(|id| variants.contains_key(id));
        }
        if variants
            .values()
            .any(|variant| !validate_defaults(&variant.defaults, &capabilities))
        {
            return Err(ModelLocalError::Provider(DynamicCompileError::Variant));
        }
        let headers = merge_headers_onto(
            global_headers,
            [
                (
                    authored.map_or(&EMPTY_HEADERS, |value| &value.headers),
                    format!("provider `{provider_id}`"),
                ),
                (
                    override_.map_or(&EMPTY_HEADERS, |value| &value.headers),
                    format!("provider `{provider_id}` model `{}`", model.id),
                ),
            ],
        )
        .map_err(ModelLocalError::Provider)?;
        for variant in variants.values_mut() {
            variant.headers = merge_headers_onto(
                &headers,
                [(
                    &*variant.headers,
                    format!(
                        "provider `{provider_id}` model `{}` variant `{}`",
                        model.id, variant.id
                    ),
                )],
            )
            .map_err(ModelLocalError::Provider)?;
        }
        let display_name = override_
            .and_then(|value| value.display_name.clone())
            .unwrap_or_else(|| model.name.clone());
        let status = if setup.is_none() {
            CompiledModelStatus::SetupUnavailable
        } else if auth.source == AuthSourceCategory::Unavailable {
            CompiledModelStatus::CredentialsUnavailable
        } else {
            CompiledModelStatus::Available
        };
        let behavior_fingerprint = fingerprint(
            "cookie-agent/dynamic-model-behavior/v1",
            &(
                (
                    self.registry.revision(),
                    COMPILER_VERSION,
                    catalog_revision,
                    provider_id,
                    &model.id,
                    &wire_model_id,
                    resolved.recipe.family.id(),
                    &adapter_id,
                    adapter,
                ),
                &endpoint,
                &setup,
                &auth,
                &capabilities,
                &defaults,
                &options,
                &headers,
                &variants,
                &variant_order,
                &default_variant,
                "managed_catalog",
            ),
        );
        let compiled = CompiledDynamicModel {
            custom: false,
            id: model.id.clone(),
            wire_model_id,
            display_name,
            family_id: resolved.recipe.family.id().to_owned(),
            effective_npm: resolved.npm.clone(),
            adapter_id,
            resolved_shape: if matches!(
                adapter,
                OvenAdapterFamily::OpenaiResponses | OvenAdapterFamily::AzureOpenaiResponses
            ) {
                "responses"
            } else {
                "chat"
            }
            .to_owned(),
            reasoning_field: match model.interleaved {
                Some(crate::catalog::CatalogInterleaved::Reasoning) => "reasoning",
                Some(crate::catalog::CatalogInterleaved::ReasoningContent)
                | Some(crate::catalog::CatalogInterleaved::Default)
                | None => "reasoning_content",
            }
            .to_owned(),
            thinking_toggle,
            adapter,
            endpoint,
            setup,
            auth,
            capabilities,
            replay_declaration: None,
            native_compaction_allowed,
            in_stream_compaction,
            deferred_tools_setting,
            reasoning_binding_setting,
            defaults,
            options,
            headers,
            cost: model.cost.clone(),
            variants,
            variant_order,
            default_variant,
            status,
            behavior_fingerprint,
        };
        compiled.validate_settings().map_err(|error| {
            if override_.is_some() {
                ModelLocalError::Provider(error)
            } else {
                ModelLocalError::Unsupported(error.to_string())
            }
        })?;
        Ok(compiled)
    }

    pub fn compile_custom(
        &self,
        provider_id: &ProviderId,
        provider: &CustomProvider,
    ) -> Result<CompiledDynamicProvider, DynamicCompileError> {
        self.compile_custom_with_headers(provider_id, provider, &BTreeMap::new())
    }

    pub fn compile_custom_with_headers(
        &self,
        provider_id: &ProviderId,
        provider: &CustomProvider,
        global_headers: &BTreeMap<HeaderName, SafeStaticHeaderValue>,
    ) -> Result<CompiledDynamicProvider, DynamicCompileError> {
        let global_headers = global_header_base(global_headers)?;
        let adapter = OvenAdapterFamily::parse(provider.adaptor.as_str())
            .ok_or(DynamicCompileError::UnsupportedAdapter)?;
        crate::authoring::validate_provider_cache(provider.cache.as_ref(), adapter.id())
            .map_err(DynamicCompileError::Cache)?;
        validate_custom_endpoint(adapter, &provider.endpoint).map_err(|_| {
            let crate::adapters::BaseUrlOverridePolicy::CustomHttpsOrReviewedLoopback { path } =
                crate::adapters::custom_endpoint_policy(adapter)
            else {
                return DynamicCompileError::Endpoint;
            };
            DynamicCompileError::EndpointSelection(format!(
                "invalid_endpoint: provider `{provider_id}` needs HTTPS or a loopback URL like \
                 http://127.0.0.1:8080{path} with a non-default port and that exact path"
            ))
        })?;
        let setup_recipe = custom_setup_recipe(adapter);
        let setup = validate_setup(setup_recipe, &provider.setup)
            .map_err(|_| DynamicCompileError::Setup)?;
        let auth_method = validate_auth_definition(&provider.auth, adapter.allowed_auth_methods())
            .map_err(|_| DynamicCompileError::Auth)?;
        let auth = custom_auth_shape(&provider.auth, auth_method);
        let mut models = BTreeMap::new();
        let mut unsupported_models = Vec::new();
        for (id, model) in &provider.models {
            let options = model.options.resolve();
            let resolved_adapter = adapter.with_endpoint(options.request_endpoint)?;
            let wire = wire_adapter_for_custom(resolved_adapter);
            let mut capabilities = model.capabilities.resolve(resolved_adapter);
            let defaults = model.defaults.resolve();
            if crate::adapters::uses_anthropic_api_2026_10_21(
                resolved_adapter,
                provider_id.as_str(),
                true,
            ) && (capabilities.temperature
                || capabilities.top_p
                || model.defaults.sets_sampling()
                || model.variants.values().any(|variant| {
                    variant
                        .generation_options
                        .as_ref()
                        .is_some_and(crate::authoring::PartialRequestDefaults::sets_sampling)
                }))
            {
                return Err(DynamicCompileError::AnthropicSampling);
            }
            let wire_model_id = model.model_id.clone().map_or_else(
                || provider_wire_model_id(id, resolved_adapter, Some(&setup)),
                Ok,
            )?;
            if model.capabilities.native_replay.is_none() {
                capabilities.native_replay =
                    automatic_replay(resolved_adapter, capabilities.reasoning, &wire_model_id);
            }
            let reasoning_binding_setting = model.capabilities.reasoning_binding;
            if reasoning_binding_setting.is_none() {
                capabilities.reasoning_binding = automatic_reasoning_binding(
                    resolved_adapter,
                    capabilities.reasoning,
                    &wire_model_id,
                );
            }
            let native_compaction_allowed = model.capabilities.compaction.is_none();
            if native_compaction_allowed {
                capabilities.compaction =
                    native_compaction_capability(resolved_adapter, true, Some(&setup));
            }
            if !validate_capability_shape(&capabilities)
                || validate_capability_ceiling(resolved_adapter, &capabilities).is_err()
                || !validate_defaults(&defaults, &capabilities)
                || !validate_custom_options(&options, resolved_adapter)
            {
                return Err(DynamicCompileError::CustomModel);
            }
            let (mut variants, variant_order, default_variant) = custom_variants(
                &model.variants,
                model.default_variant.as_ref(),
                &defaults,
                &options,
            )
            .map_err(|_| DynamicCompileError::Variant)?;
            let headers = merge_headers_onto(
                &global_headers,
                [
                    (&provider.headers, format!("provider `{provider_id}`")),
                    (
                        &model.headers,
                        format!("provider `{provider_id}` model `{id}`"),
                    ),
                ],
            )?;
            for variant in variants.values_mut() {
                variant.headers = merge_headers_onto(
                    &headers,
                    [(
                        &*variant.headers,
                        format!(
                            "provider `{provider_id}` model `{id}` variant `{}`",
                            variant.id
                        ),
                    )],
                )?;
            }
            if !model.enabled {
                continue;
            }
            if !capabilities.tool_calling {
                unsupported_models.push(UnsupportedModel {
                    id: id.clone(),
                    kind: UnsupportedModelKind::Unsupported,
                    reason: NO_TOOL_CALLING_REASON.to_owned(),
                });
                continue;
            }
            let endpoint = provider.endpoint.as_str().trim_end_matches('/').to_owned();
            let deferred_tools_setting = model.capabilities.deferred_tools;
            let custom_adapter_id = wire.adapter_id;
            capabilities.deferred_tools = if loads_deferred_tools(resolved_adapter) {
                deferred_tools_support(
                    resolved_adapter,
                    custom_adapter_id,
                    deferred_tools_setting,
                    true,
                    Some(&endpoint),
                    wire_model_id.as_str(),
                )
            } else if deferred_tools_setting == Some(crate::DeferredToolsSetting::Native) {
                return Err(DynamicCompileError::CustomModel);
            } else {
                crate::DeferredToolsSupport::Unsupported
            };
            let safe_headers = headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect::<Vec<_>>();
            let behavior_fingerprint = fingerprint(
                "cookie-agent/custom-model-behavior/v1",
                &(
                    self.registry.revision(),
                    COMPILER_VERSION,
                    provider_id,
                    id,
                    wire.adapter_id,
                    adapter,
                    &endpoint,
                    &setup,
                    &auth,
                    &safe_headers,
                    &capabilities,
                    &model.defaults,
                    &options,
                    (&variants, &variant_order, &default_variant, &wire_model_id),
                    "custom_authored",
                ),
            );
            models.insert(
                id.clone(),
                CompiledDynamicModel {
                    custom: true,
                    id: id.clone(),
                    wire_model_id,
                    display_name: model.display_name.clone(),
                    family_id: "custom".into(),
                    effective_npm: "custom".into(),
                    adapter_id: if adapter == OvenAdapterFamily::OpenaiCompatible {
                        format!(
                            "oven.openai-compatible.{}.{}",
                            if resolved_adapter == OvenAdapterFamily::OpenaiResponses {
                                "responses"
                            } else {
                                "chat"
                            },
                            provider_id
                        )
                    } else {
                        wire.adapter_id.into()
                    },
                    resolved_shape: if resolved_adapter == OvenAdapterFamily::OpenaiResponses
                        || resolved_adapter == OvenAdapterFamily::AzureOpenaiResponses
                    {
                        "responses"
                    } else {
                        "chat"
                    }
                    .into(),
                    reasoning_field: "reasoning_content".into(),
                    thinking_toggle: None,
                    adapter: resolved_adapter,
                    endpoint: Some(endpoint),
                    setup: Some(setup.clone()),
                    auth: auth.clone(),
                    capabilities,
                    replay_declaration: model.capabilities.native_replay,
                    native_compaction_allowed,
                    in_stream_compaction: false,
                    deferred_tools_setting,
                    reasoning_binding_setting,
                    defaults,
                    options,
                    headers,
                    cost: None,
                    variants,
                    variant_order,
                    default_variant,
                    status: CompiledModelStatus::Available,
                    behavior_fingerprint,
                },
            );
            models[id].validate_settings()?;
        }
        let safe_headers = provider
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        let provider_fingerprint = fingerprint(
            "cookie-agent/custom-provider/v1",
            &(
                self.registry.revision(),
                COMPILER_VERSION,
                provider_id,
                provider.endpoint.as_str(),
                adapter,
                &setup,
                &auth,
                &safe_headers,
                models
                    .iter()
                    .map(|(id, model)| (id, &model.behavior_fingerprint))
                    .collect::<Vec<_>>(),
                &unsupported_models,
            ),
        );
        Ok(CompiledDynamicProvider {
            id: provider_id.clone(),
            models,
            unsupported_models,
            fingerprint: provider_fingerprint,
        })
    }
}

static EMPTY_HEADERS: BTreeMap<HeaderName, SafeStaticHeaderValue> = BTreeMap::new();

/// Endpoint of one managed model when the provider has an authored `base_url`.
///
/// The authored URL replaces the provider-level catalog API URL. A model that
/// pins its own catalog API URL on the same origin as the provider's (mixed
/// gateways such as zenmux or ofox serve Anthropic under `/anthropic/v1`) is
/// rebased: the path suffix where it differs from the provider API is swapped
/// in for the provider's suffix at the end of `base_url`. When `base_url` does
/// not end with that suffix it is a gateway with its own layout, and every
/// model goes to `base_url` itself. A model API on another origin is a
/// separate upstream and is kept.
pub(crate) fn authored_model_endpoint(
    base_url: &str,
    provider_api: Option<&str>,
    model_api: Option<&str>,
) -> String {
    let base_url = base_url.trim_end_matches('/');
    let (Some(provider_api), Some(model_api)) = (provider_api, model_api) else {
        return model_api.map_or(base_url, |api| api).to_owned();
    };
    let (provider_origin, provider_path) = split_origin(provider_api);
    let (model_origin, model_path) = split_origin(model_api);
    if provider_origin != model_origin {
        return model_api.to_owned();
    }
    let common = provider_path
        .iter()
        .zip(&model_path)
        .take_while(|(left, right)| left == right)
        .count();
    let (base_origin, base_path) = split_origin(base_url);
    let Some(kept) = base_path
        .len()
        .checked_sub(provider_path.len() - common)
        .filter(|kept| base_path[*kept..] == provider_path[common..])
    else {
        return base_url.to_owned();
    };
    let mut endpoint = base_origin.to_owned();
    for segment in base_path[..kept].iter().chain(&model_path[common..]) {
        endpoint.push('/');
        endpoint.push_str(segment);
    }
    endpoint
}

/// Splits a URL (or `${PLACEHOLDER}` template) into its origin and non-empty
/// path segments.
fn split_origin(url: &str) -> (&str, Vec<&str>) {
    let authority = url.find("://").map_or(0, |index| index + 3);
    let end = url[authority..]
        .find('/')
        .map_or(url.len(), |index| authority + index);
    (
        &url[..end],
        url[end..]
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect(),
    )
}

/// The global headers as the base every model composes onto.
pub(crate) fn global_header_base(
    global: &BTreeMap<HeaderName, SafeStaticHeaderValue>,
) -> Result<SharedHeaders, DynamicCompileError> {
    merge_headers_onto(&SharedHeaders::default(), [(global, "global".to_owned())])
}

/// Composes `base`, already composed, with `layers` in order. With nothing to
/// add, the result is `base` itself.
pub(crate) fn merge_headers_onto<'a>(
    base: &SharedHeaders,
    layers: impl IntoIterator<Item = (&'a BTreeMap<HeaderName, SafeStaticHeaderValue>, String)>,
) -> Result<SharedHeaders, DynamicCompileError> {
    let mut merged: Option<BTreeMap<HeaderName, SafeStaticHeaderValue>> = None;
    for (layer, scope) in layers {
        validate_header_ownership(layer, scope).map_err(DynamicCompileError::StaticHeaders)?;
        if layer.is_empty() {
            continue;
        }
        let merged = merged.get_or_insert_with(|| (**base).clone());
        for (name, value) in layer {
            if value.as_str().is_empty() {
                merged.remove(name);
            } else {
                merged.insert(name.clone(), value.clone());
            }
        }
    }
    let Some(merged) = merged else {
        return Ok(base.clone());
    };
    validate_header_limits(&merged).map_err(DynamicCompileError::StaticHeaders)?;
    Ok(std::sync::Arc::new(merged))
}

pub(crate) fn validate_managed_cache(
    record: &CatalogProviderRecord,
    authored: Option<&ModelsDevProvider>,
    family: &'static FamilyRecipe,
) -> Result<(), DynamicCompileError> {
    let Some(authored) = authored else {
        return Ok(());
    };
    let Some(cache) = authored.cache.as_ref() else {
        return Ok(());
    };
    cache.validate_supported_shape().map_err(|error| {
        DynamicCompileError::Cache(format!("provider `{}`: {error}", record.id))
    })?;

    let mut adapters = BTreeSet::from([managed_provider_adapter(
        family.family,
        None,
        record.shape.as_deref(),
    )]);
    for (model_id, entry) in &record.models {
        let Some(model) = entry.record.as_ref() else {
            continue;
        };
        let override_ = authored.model_overrides.get(model_id);
        if let Ok(resolved) = resolve_model(record, model, None, None) {
            let adapter = resolved
                .adapter
                .with_endpoint(override_.and_then(|value| value.options.request_endpoint))?;
            adapters.insert(
                if resolved.recipe.family == FamilyKind::OpenAiCompatibleChat {
                    OvenAdapterFamily::OpenaiCompatible
                } else {
                    adapter
                },
            );
        }
    }
    for adapter in adapters {
        crate::authoring::validate_provider_cache(Some(cache), adapter.id()).map_err(|error| {
            DynamicCompileError::Cache(format!("provider `{}`: {error}", record.id))
        })?;
    }
    Ok(())
}

pub(crate) fn managed_provider_adapter(
    family: FamilyKind,
    authored_shape: Option<crate::ManagedModelShape>,
    catalog_shape: Option<&str>,
) -> OvenAdapterFamily {
    let responses = matches!(authored_shape, Some(crate::ManagedModelShape::Responses))
        || authored_shape.is_none() && catalog_shape == Some("responses")
        || authored_shape.is_none() && catalog_shape.is_none() && family == FamilyKind::OpenAi;
    match family {
        FamilyKind::OpenAiCompatibleChat => OvenAdapterFamily::OpenaiCompatible,
        FamilyKind::Anthropic => OvenAdapterFamily::AnthropicCompatible,
        FamilyKind::OpenAi if responses => OvenAdapterFamily::OpenaiResponses,
        FamilyKind::OpenAi => OvenAdapterFamily::OpenaiChat,
        FamilyKind::Google => OvenAdapterFamily::GoogleGemini,
        FamilyKind::Vertex | FamilyKind::VertexAnthropic => OvenAdapterFamily::GoogleVertexGemini,
        FamilyKind::Bedrock if responses => OvenAdapterFamily::OpenaiResponses,
        FamilyKind::Bedrock => OvenAdapterFamily::AwsBedrockConverse,
        FamilyKind::Azure if responses => OvenAdapterFamily::AzureOpenaiResponses,
        FamilyKind::Azure => OvenAdapterFamily::AzureOpenaiChat,
        FamilyKind::Cohere => OvenAdapterFamily::CohereV2Chat,
        FamilyKind::ChatGpt => OvenAdapterFamily::OpenaiResponses,
    }
}

/// The setup fields an Azure deployment needs for native compaction, which
/// scopes the window to an explicit deployment revision.
const AZURE_DEPLOYMENT_SETUP: [&str; 3] = ["model", "version", "deployment_type"];

/// Native compaction for every Responses adapter the configuration allows:
/// OpenAI Responses, official or compatible, and Azure OpenAI Responses with
/// its deployment metadata in `setup`.
/// Whether an adapter can load deferred tools at all.
pub(crate) const fn loads_deferred_tools(adapter: OvenAdapterFamily) -> bool {
    matches!(
        adapter,
        OvenAdapterFamily::Anthropic
            | OvenAdapterFamily::AnthropicCompatible
            | OvenAdapterFamily::OpenaiResponses
            | OvenAdapterFamily::AzureOpenaiResponses
            | OvenAdapterFamily::OpenaiCompatible
    )
}

/// Whether a model on an adapter that can load deferred tools does
/// (deferred tools in cookie, section 3): a setting wins; otherwise a Claude
/// model that supports tool search on Anthropic's own endpoint, and OpenAI
/// and Azure Responses, are verified, and any other model on an Anthropic
/// adapter is attempted.
fn deferred_tools_support(
    adapter: OvenAdapterFamily,
    adapter_id: &str,
    setting: Option<crate::DeferredToolsSetting>,
    custom: bool,
    endpoint: Option<&str>,
    wire_model_id: &str,
) -> crate::DeferredToolsSupport {
    use crate::{DeferredToolsSetting, DeferredToolsSupport};
    match setting {
        Some(DeferredToolsSetting::Native) => return DeferredToolsSupport::Native,
        Some(DeferredToolsSetting::Unsupported) => return DeferredToolsSupport::Unsupported,
        None => {}
    }
    match adapter {
        OvenAdapterFamily::Anthropic | OvenAdapterFamily::AnthropicCompatible => {
            if claude_supports_tool_search(wire_model_id)
                && endpoint.is_some_and(is_anthropic_endpoint)
            {
                DeferredToolsSupport::Native
            } else {
                DeferredToolsSupport::Attempted
            }
        }
        OvenAdapterFamily::OpenaiResponses
            if !custom && adapter_id == OvenAdapterFamily::OpenaiResponses.protocol_recipe() =>
        {
            DeferredToolsSupport::Native
        }
        OvenAdapterFamily::AzureOpenaiResponses => DeferredToolsSupport::Native,
        _ => DeferredToolsSupport::Unsupported,
    }
}

/// Claude models Anthropic lists for tool search: Opus, Sonnet, and Haiku 4.5
/// and later, Fable, and Mythos.
fn claude_supports_tool_search(wire_model_id: &str) -> bool {
    let Some(rest) = wire_model_id.strip_prefix("claude-") else {
        return false;
    };
    let mut parts = rest.split('-');
    match parts.next() {
        Some("fable" | "mythos") => true,
        Some("opus" | "sonnet" | "haiku") => {
            let major = parts.next().and_then(|part| part.parse::<u32>().ok());
            // A date suffix (claude-sonnet-4-20250514) is not a minor version.
            let minor = parts
                .next()
                .filter(|part| part.len() <= 2)
                .and_then(|part| part.parse::<u32>().ok());
            matches!((major, minor), (Some(5..), _) | (Some(4), Some(5..)))
        }
        _ => false,
    }
}

/// Whether `endpoint` is Anthropic's own API rather than a gateway.
fn is_anthropic_endpoint(endpoint: &str) -> bool {
    let rest = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint);
    let host = rest.split(['/', ':', '?']).next().unwrap_or_default();
    host.eq_ignore_ascii_case("api.anthropic.com")
}

fn native_compaction_capability(
    adapter: OvenAdapterFamily,
    allowed: bool,
    setup: Option<&ValidatedSetup>,
) -> crate::CompactionCapability {
    let supported = match adapter {
        OvenAdapterFamily::OpenaiResponses => true,
        OvenAdapterFamily::AzureOpenaiResponses => setup.is_some_and(|setup| {
            AZURE_DEPLOYMENT_SETUP.iter().all(|field| {
                setup
                    .values
                    .get(*field)
                    .is_some_and(|value| !value.is_empty())
            })
        }),
        _ => false,
    };
    if allowed && supported {
        crate::CompactionCapability::Native
    } else {
        crate::CompactionCapability::Unsupported
    }
}

enum ModelLocalError {
    Unsupported(String),
    Provider(DynamicCompileError),
}

fn resolved_managed_setup_and_endpoint(
    _provider_family: &'static FamilyRecipe,
    family: FamilyKind,
    template: Option<&str>,
    authored: Option<&ModelsDevProvider>,
) -> Result<(Option<ValidatedSetup>, Option<String>), ModelLocalError> {
    if template.is_none() && family != FamilyKind::Vertex {
        return Ok((None, None));
    }
    let input = authored
        .map(|value| &value.setup)
        .cloned()
        .unwrap_or_default();
    let mut values = BTreeMap::new();
    for (id, value) in &input {
        let crate::authoring::SafeSetupValue::String(value) = value else {
            return Err(ModelLocalError::Provider(DynamicCompileError::Setup));
        };
        values.insert(id.as_str().to_owned(), value.as_str().to_owned());
    }
    let mut required = template
        .map(placeholders)
        .unwrap_or_default()
        .into_iter()
        .map(|name| crate::recipes::setup_field_name(&name))
        .collect::<Vec<_>>();
    match family {
        FamilyKind::Vertex => required.extend(["project".into(), "location".into()]),
        FamilyKind::Bedrock => required.push("region".into()),
        FamilyKind::Azure => required.push("resource_name".into()),
        _ => {}
    }
    required.sort();
    required.dedup();
    if required.iter().any(|field| !values.contains_key(field)) {
        return Ok((None, None));
    }
    let endpoint = template
        .and_then(|template| substitute_placeholders(template, &values))
        .map(|value| value.trim_end_matches('/').to_owned())
        .or_else(|| match family {
            FamilyKind::Vertex => Some(format!(
                "https://{}-aiplatform.googleapis.com/v1/projects/{}/locations/{}",
                values.get("location")?,
                values.get("project")?,
                values.get("location")?
            )),
            _ => None,
        });
    let setup = ValidatedSetup {
        recipe_id: "family-derived-setup-v1",
        values,
    };
    Ok((Some(setup), endpoint))
}

fn managed_auth(
    provider_family: &FamilyRecipe,
    effective_recipe: &FamilyRecipe,
    required_method: Option<&'static str>,
    authored: Option<&ModelsDevProvider>,
) -> Result<CompiledAuthShape, ModelLocalError> {
    if let Some(authored) = authored {
        if authored.api_key.is_some() {
            let source_method = provider_family.default_auth_method;
            let target_method = compatible_model_auth(
                source_method,
                provider_family,
                effective_recipe,
                required_method,
            );
            let Some(method) = target_method.and_then(auth_method) else {
                return Ok(auth_shape(
                    auth_method(effective_recipe.default_auth_method)
                        .ok_or(ModelLocalError::Provider(DynamicCompileError::Auth))?,
                    BTreeMap::new(),
                    AuthSourceCategory::Unavailable,
                ));
            };
            let required_api_key = method.credentials.len() == 1
                && method.credentials[0].required
                && method.credentials[0].name == "api_key";
            if !required_api_key {
                return Err(ModelLocalError::Provider(DynamicCompileError::Auth));
            }
            return Ok(auth_shape(
                method,
                BTreeMap::new(),
                AuthSourceCategory::AuthoredApiKey,
            ));
        }
        if let Some(auth) = &authored.auth_override {
            let target_method = compatible_model_auth(
                auth.method.as_str(),
                provider_family,
                effective_recipe,
                required_method,
            );
            let Some(method) = target_method.and_then(auth_method) else {
                return Ok(auth_shape(
                    auth_method(effective_recipe.default_auth_method)
                        .ok_or(ModelLocalError::Provider(DynamicCompileError::Auth))?,
                    BTreeMap::new(),
                    AuthSourceCategory::Unavailable,
                ));
            };
            return Ok(auth_shape(
                method,
                BTreeMap::new(),
                AuthSourceCategory::AuthoredOverride,
            ));
        }
    }
    let method = auth_method(required_method.unwrap_or(effective_recipe.default_auth_method))
        .ok_or(ModelLocalError::Provider(DynamicCompileError::Auth))?;
    Ok(auth_shape(
        method,
        BTreeMap::new(),
        AuthSourceCategory::Unavailable,
    ))
}

fn compatible_model_auth(
    source_method: &str,
    provider_family: &FamilyRecipe,
    effective_recipe: &FamilyRecipe,
    required_method: Option<&'static str>,
) -> Option<&'static str> {
    let mapped = crate::recipes::compatible_auth_method(
        source_method,
        provider_family.family,
        effective_recipe,
    )?;
    required_method.map_or(Some(mapped), |required| {
        (mapped == required).then_some(required)
    })
}

fn custom_auth_shape(
    auth: &AuthDefinition,
    method: &'static crate::recipes::AuthMethodRecipe,
) -> CompiledAuthShape {
    let parameters = auth
        .parameters
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_str().to_owned()))
        .collect();
    auth_shape(method, parameters, AuthSourceCategory::AuthoredCustom)
}

fn auth_shape(
    method: &'static crate::recipes::AuthMethodRecipe,
    safe_parameters: BTreeMap<String, String>,
    source: AuthSourceCategory,
) -> CompiledAuthShape {
    let credential_fields = method
        .credentials
        .iter()
        .map(|field| field.name.to_owned())
        .collect();
    let mut owned_headers = method
        .owned_headers
        .iter()
        .map(|value| (*value).to_owned())
        .collect::<BTreeSet<_>>();
    if method.id == "api-key-header-v1"
        && let Some(header) = safe_parameters.get("header_name")
    {
        owned_headers.insert(header.clone());
    }
    CompiledAuthShape {
        method: method.id.to_owned(),
        safe_parameters,
        credential_fields,
        owned_headers: owned_headers.into_iter().collect(),
        source,
    }
}

fn validate_custom_options(options: &ProviderOptions, adapter: OvenAdapterFamily) -> bool {
    let has_openai =
        options.organization.is_some() || options.project.is_some() || options.store.is_some();
    let has_anthropic = !options.beta.is_empty();
    let has_compatible = options.request_endpoint.is_some()
        && !matches!(
            adapter,
            OvenAdapterFamily::OpenaiChat
                | OvenAdapterFamily::OpenaiResponses
                | OvenAdapterFamily::OpenaiCompatible
                | OvenAdapterFamily::AzureOpenaiChat
                | OvenAdapterFamily::AzureOpenaiResponses
        );
    let has_setup_leak = options.api_version.is_some()
        || options.location.is_some()
        || options.region.is_some()
        || options.deployment.is_some();
    !has_setup_leak
        && match adapter {
            OvenAdapterFamily::Anthropic | OvenAdapterFamily::AnthropicCompatible => {
                !has_openai && !has_compatible
            }
            OvenAdapterFamily::OpenaiChat => {
                !has_anthropic && !has_compatible && options.store.is_none()
            }
            OvenAdapterFamily::OpenaiResponses => !has_anthropic && !has_compatible,
            OvenAdapterFamily::OpenaiCompatible => !has_anthropic && !has_openai,
            OvenAdapterFamily::GoogleGemini
            | OvenAdapterFamily::GoogleVertexGemini
            | OvenAdapterFamily::AwsBedrockConverse
            | OvenAdapterFamily::AzureOpenaiChat
            | OvenAdapterFamily::AzureOpenaiResponses
            | OvenAdapterFamily::CohereV2Chat => !has_anthropic && !has_openai && !has_compatible,
        }
}

fn reasoning_supported(
    reasoning: Option<&crate::ReasoningBehavior>,
    adapter: OvenAdapterFamily,
    thinking_toggle: Option<CompatibleThinkingToggle>,
) -> bool {
    match reasoning {
        None => true,
        Some(crate::ReasoningBehavior::Effort { .. }) => adapter != OvenAdapterFamily::CohereV2Chat,
        Some(crate::ReasoningBehavior::Toggle { .. })
            if adapter == OvenAdapterFamily::OpenaiCompatible =>
        {
            matches!(
                thinking_toggle,
                Some(
                    CompatibleThinkingToggle::ThinkingType
                        | CompatibleThinkingToggle::EnableThinking
                )
            )
        }
        Some(
            crate::ReasoningBehavior::Toggle { .. } | crate::ReasoningBehavior::BudgetTokens { .. },
        ) => matches!(
            adapter,
            OvenAdapterFamily::Anthropic
                | OvenAdapterFamily::AnthropicCompatible
                | OvenAdapterFamily::AwsBedrockConverse
                | OvenAdapterFamily::GoogleGemini
                | OvenAdapterFamily::GoogleVertexGemini
                | OvenAdapterFamily::CohereV2Chat
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::authored_model_endpoint;

    #[test]
    fn bedrock_claude_ids_bind_their_reasoning() {
        use super::{OvenAdapterFamily, automatic_reasoning_binding};
        use crate::ReasoningBinding::{None, Prefix};
        let binding = |adapter, wire: &str, reasoning| {
            automatic_reasoning_binding(
                adapter,
                reasoning,
                &crate::authoring::WireModelId::new(wire).unwrap(),
            )
        };
        let bedrock = OvenAdapterFamily::AwsBedrockConverse;
        assert_eq!(
            binding(bedrock, "us.anthropic.claude-sonnet-5-5-v1:0", true),
            Prefix
        );
        assert_eq!(binding(bedrock, "anthropic.claude-haiku-5-5", true), Prefix);
        assert_eq!(binding(bedrock, "amazon.nova-pro-v1:0", true), None);
        assert_eq!(
            binding(
                OvenAdapterFamily::OpenaiCompatible,
                "claude-sonnet-5-5",
                true
            ),
            None
        );
    }

    #[test]
    fn authored_base_url_rebases_same_origin_model_endpoints() {
        let rebase = |base, provider, model| authored_model_endpoint(base, provider, model);
        // Models without their own API URL, or with the provider's, use base_url.
        let zen = Some("https://zenmux.ai/api/v1");
        assert_eq!(
            rebase("https://gw.test/v1/", zen, None),
            "https://gw.test/v1"
        );
        assert_eq!(rebase("https://gw.test/v1", zen, zen), "https://gw.test/v1");
        // Same-origin model endpoints keep their path difference.
        assert_eq!(
            rebase(
                "https://gw.test/zen/v1",
                zen,
                Some("https://zenmux.ai/api/anthropic/v1")
            ),
            "https://gw.test/zen/anthropic/v1"
        );
        assert_eq!(
            rebase(
                "https://gw.test/v1",
                Some("https://api.ofox.ai/v1"),
                Some("https://api.ofox.ai/gemini/v1beta")
            ),
            "https://gw.test/gemini/v1beta"
        );
        assert_eq!(
            rebase(
                "https://gw.test/v1",
                Some("${NEON_AI_GATEWAY_BASE_URL}/v1"),
                Some("${NEON_AI_GATEWAY_BASE_URL}/openai/v1")
            ),
            "https://gw.test/openai/v1"
        );
        // A gateway with its own layout serves every model at base_url.
        assert_eq!(
            rebase(
                "https://gw.test/proxy",
                zen,
                Some("https://zenmux.ai/api/anthropic/v1")
            ),
            "https://gw.test/proxy"
        );
        // Another origin is a separate upstream.
        assert_eq!(
            rebase(
                "https://gw.test/v1",
                Some("https://cc.freemodel.dev/v1"),
                Some("https://api.freemodel.dev/v1")
            ),
            "https://api.freemodel.dev/v1"
        );
        assert_eq!(
            rebase("https://gw.test/v1", None, Some("https://other.test/v1")),
            "https://other.test/v1"
        );
        assert_eq!(
            rebase("https://gw.test/v1", None, None),
            "https://gw.test/v1"
        );
    }
}
