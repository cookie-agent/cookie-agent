//! Strict provider authoring data transfer objects.

mod cache;
mod model;

pub use model::{
    AdaptorOptions, AuthoredCapabilities, ModelPricing, RequestEndpoint, VariantDefinition,
    WireModelId,
};

pub use cache::{
    AnthropicCacheConfig, BedrockCacheConfig, CacheLayer, CacheTtl, CacheTtls, OpenAiCacheConfig,
    OpenAiCacheMode, OpenAiCompatibleCacheConfig, OpenAiPromptCacheRetention, OpenAiPromptCacheTtl,
    ProviderCacheConfig, StructuralCacheConfig,
};

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use cookie_agent_identity::{
    AdapterId, AuthFieldName, AuthMethodId, AuthParameterId, ConfiguredModelDefault,
    ProviderModelId, SafeCode, SetupFieldId, VariantId,
};
use http::HeaderName as HttpHeaderName;
use serde::{Deserialize, Deserializer, Serialize, de};
use url::Url;
use zeroize::Zeroize;

pub use crate::model_types::{
    CancellationCapability, CompactionCapability, FiniteF32, MediaCapability, MediaKind, MimeType,
    Modality, ModelCapabilities, NativeCompactionConfig, ProviderOptions as CustomProviderOptions,
    ReasoningBehavior, ReplayCapability, RequestDefaults, ToolChoice,
};

const MAX_ENDPOINT_BYTES: usize = 2048;
const MAX_SETUP_STRING_BYTES: usize = 8192;
const MAX_HEADER_ENTRIES: usize = 64;
const MAX_HEADER_NAME_BYTES: usize = 128;
const MAX_HEADER_VALUE_BYTES: usize = 8192;
const MAX_HEADER_AGGREGATE_BYTES: usize = 65_536;

/// Secret-bearing string. Formatting and serialization are deliberately unavailable.
#[derive(Clone, Eq, PartialEq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Result<Self, AuthoringError> {
        let value = value.into();
        if value.is_empty() {
            Err(AuthoringError::EmptySecret)
        } else {
            Ok(Self(value))
        }
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretString(<redacted>)")
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Absolute, query-free endpoint URL accepted in provider configuration.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct EndpointUrl(String);

impl EndpointUrl {
    pub fn new(value: impl Into<String>) -> Result<Self, AuthoringError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_ENDPOINT_BYTES {
            return Err(AuthoringError::Endpoint);
        }
        let parsed = Url::parse(&value).map_err(|_| AuthoringError::Endpoint)?;
        if !parsed.has_host()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(AuthoringError::Endpoint);
        }
        let secure = parsed.scheme() == "https";
        let loopback_http = parsed.scheme() == "http"
            && match parsed.host() {
                Some(url::Host::Domain(host)) => host == "localhost",
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            };
        if !secure && !loopback_http {
            return Err(AuthoringError::Endpoint);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for EndpointUrl {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct BoundedSetupString(String);

impl BoundedSetupString {
    pub fn new(value: impl Into<String>) -> Result<Self, AuthoringError> {
        let value = value.into();
        if value.len() <= MAX_SETUP_STRING_BYTES && !value.chars().any(char::is_control) {
            Ok(Self(value))
        } else {
            Err(AuthoringError::SetupValue)
        }
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for BoundedSetupString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SafeSetupValue {
    String(BoundedSetupString),
    Code(SafeCode),
    Integer(i64),
    Bool(bool),
}

pub type ConfigSetupValue = SafeSetupValue;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct SafeAuthParameterValue(String);

impl SafeAuthParameterValue {
    pub fn new(value: impl Into<String>) -> Result<Self, AuthoringError> {
        let value = value.into();
        if !value.is_empty()
            && value.len() <= 512
            && !value.chars().any(char::is_control)
            && !value.contains("${env:")
        {
            Ok(Self(value))
        } else {
            Err(AuthoringError::AuthParameter)
        }
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SafeAuthParameterValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct HeaderName(String);

impl HeaderName {
    pub fn new(value: impl Into<String>) -> Result<Self, AuthoringError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_HEADER_NAME_BYTES || !value.is_ascii() {
            return Err(AuthoringError::HeaderName);
        }
        let canonical = value.to_ascii_lowercase();
        HttpHeaderName::from_bytes(canonical.as_bytes()).map_err(|_| AuthoringError::HeaderName)?;
        Ok(Self(canonical))
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for HeaderName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct SafeStaticHeaderValue(String);

impl SafeStaticHeaderValue {
    pub fn new(value: impl Into<String>) -> Result<Self, AuthoringError> {
        let value = value.into();
        if value.len() <= MAX_HEADER_VALUE_BYTES
            && !value
                .chars()
                .any(|c| c.is_control() || ('\u{7f}'..='\u{9f}').contains(&c))
        {
            Ok(Self(value))
        } else {
            Err(AuthoringError::HeaderValue)
        }
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SafeStaticHeaderValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthOverride {
    pub method: AuthMethodId,
    pub values: BTreeMap<AuthFieldName, SecretString>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthDefinition {
    pub method: AuthMethodId,
    #[serde(default)]
    pub parameters: BTreeMap<AuthParameterId, SafeAuthParameterValue>,
    pub values: BTreeMap<AuthFieldName, SecretString>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialRequestDefaults {
    pub temperature: Option<FiniteF32>,
    pub top_p: Option<FiniteF32>,
    pub max_output_tokens: Option<u64>,
    pub stop: Option<Vec<String>>,
    pub seed: Option<i64>,
    pub tool_choice: Option<ToolChoice>,
}

impl PartialRequestDefaults {
    /// Whether these options set `temperature` or `top_p`.
    #[must_use]
    pub fn sets_sampling(&self) -> bool {
        self.temperature.is_some() || self.top_p.is_some()
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedModelOverride {
    pub enabled: Option<bool>,
    pub model_id: Option<WireModelId>,
    pub display_name: Option<String>,
    #[serde(default, rename = "generation_options")]
    pub defaults: PartialRequestDefaults,
    #[serde(default, rename = "adaptor_options")]
    pub options: AdaptorOptions,
    pub pricing: Option<ModelPricing>,
    #[serde(default)]
    pub variants: indexmap::IndexMap<VariantId, VariantDefinition>,
    pub default_variant: Option<ConfiguredModelDefault>,
    #[serde(default)]
    pub compaction: NativeCompactionConfig,
    /// Whether the model loads deferred tools; omitted, the automatic rules
    /// decide.
    pub deferred_tools: Option<crate::DeferredToolsSetting>,
    /// Whether the model binds replayed reasoning to its prefix; omitted, the
    /// automatic rules decide.
    pub reasoning_binding: Option<crate::ReasoningBinding>,
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: BTreeMap<HeaderName, SafeStaticHeaderValue>,
    /// How long the provider keeps this model's prompt cache, such as
    /// `"1h"` (`"0s"` never expires), where cookie sets no TTL itself
    /// (`docs/site/specs/cache-aware-idle.md` section 4.1). The
    /// configuration loader checks it.
    pub cache_ttl: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ManagedModelShape {
    Chat,
    Responses,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelsDevProvider {
    pub base_url: Option<EndpointUrl>,
    #[serde(default)]
    pub setup: BTreeMap<SetupFieldId, ConfigSetupValue>,
    pub api_key: Option<SecretString>,
    pub auth_override: Option<AuthOverride>,
    pub cache: Option<ProviderCacheConfig>,
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: BTreeMap<HeaderName, SafeStaticHeaderValue>,
    #[serde(default, rename = "models")]
    pub model_overrides: BTreeMap<ProviderModelId, ManagedModelOverride>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomModelDefinition {
    #[serde(default = "yes")]
    pub enabled: bool,
    pub model_id: Option<WireModelId>,
    pub display_name: String,
    pub capabilities: AuthoredCapabilities,
    #[serde(default, rename = "generation_options")]
    pub defaults: PartialRequestDefaults,
    #[serde(default, rename = "adaptor_options")]
    pub options: AdaptorOptions,
    pub pricing: Option<ModelPricing>,
    #[serde(default)]
    pub variants: indexmap::IndexMap<VariantId, VariantDefinition>,
    pub default_variant: Option<ConfiguredModelDefault>,
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: BTreeMap<HeaderName, SafeStaticHeaderValue>,
    /// As [`ManagedModelOverride::cache_ttl`].
    pub cache_ttl: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomProvider {
    pub endpoint: EndpointUrl,
    pub adaptor: AdapterId,
    pub cache: Option<ProviderCacheConfig>,
    #[serde(default)]
    pub setup: BTreeMap<SetupFieldId, ConfigSetupValue>,
    pub auth: AuthDefinition,
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: BTreeMap<HeaderName, SafeStaticHeaderValue>,
    pub models: BTreeMap<ProviderModelId, CustomModelDefinition>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum ProviderDefinition {
    ModelsDev(ModelsDevProvider),
    Custom(CustomProvider),
    /// The built-in ChatGPT provider (`source = "chatgpt"`), which is signed
    /// in rather than configured: only `headers` and `models` apply.
    #[serde(rename = "chatgpt")]
    ChatGpt(ModelsDevProvider),
}

impl ProviderDefinition {
    /// The managed (catalog-backed or built-in) provider definition.
    #[must_use]
    pub fn managed(&self) -> Option<&ModelsDevProvider> {
        match self {
            Self::ModelsDev(provider) | Self::ChatGpt(provider) => Some(provider),
            Self::Custom(_) => None,
        }
    }

    pub fn validate_for(
        &self,
        provider_id: &cookie_agent_identity::ProviderId,
    ) -> Result<(), AuthoringError> {
        let chatgpt = provider_id.as_str() == crate::chatgpt::PROVIDER_ID;
        match self {
            Self::ModelsDev(_) | Self::Custom(_) if chatgpt => {
                return Err(AuthoringError::ChatGptSource);
            }
            Self::ChatGpt(_) if !chatgpt => return Err(AuthoringError::ChatGptSource),
            Self::ChatGpt(provider) => {
                if provider.base_url.is_some()
                    || !provider.setup.is_empty()
                    || provider.api_key.is_some()
                    || provider.auth_override.is_some()
                    || provider.cache.is_some()
                {
                    return Err(AuthoringError::ChatGptFields);
                }
                validate_display_overrides(provider)?;
            }
            Self::ModelsDev(provider) => {
                if provider.api_key.is_some() && provider.auth_override.is_some() {
                    return Err(AuthoringError::AuthConflict);
                }
                if provider
                    .base_url
                    .as_ref()
                    .is_some_and(|url| !crate::adapters::is_loopback_url(url.as_str()))
                    && provider.api_key.is_none()
                    && provider.auth_override.is_none()
                {
                    return Err(AuthoringError::BaseUrlWithoutAuth);
                }
                validate_display_overrides(provider)?;
            }
            Self::Custom(provider) => {
                validate_custom(provider)?;
            }
        }
        Ok(())
    }
}

fn validate_display_overrides(provider: &ModelsDevProvider) -> Result<(), AuthoringError> {
    validate_header_ownership(&provider.headers, "provider")?;
    for (model_id, model) in &provider.model_overrides {
        validate_header_ownership(&model.headers, format!("model `{model_id}`"))?;
        for (variant_id, directive) in &model.variants {
            validate_header_ownership(
                directive.headers(),
                format!("model `{model_id}` variant `{variant_id}`"),
            )?;
        }
    }
    for value in provider
        .model_overrides
        .values()
        .filter_map(|model| model.display_name.as_deref())
    {
        validate_display_name(value)?;
    }
    Ok(())
}

fn validate_custom(provider: &CustomProvider) -> Result<(), AuthoringError> {
    if provider.models.is_empty() {
        return Err(AuthoringError::EmptyModels);
    }
    validate_auth_shape(&provider.auth, provider.adaptor.as_str())?;
    validate_provider_cache(provider.cache.as_ref(), provider.adaptor.as_str())
        .map_err(AuthoringError::Cache)?;
    validate_header_ownership(&provider.headers, "provider")?;
    for (model_id, model) in &provider.models {
        validate_header_ownership(&model.headers, format!("model `{model_id}`"))?;
        for (variant_id, directive) in &model.variants {
            validate_header_ownership(
                directive.headers(),
                format!("model `{model_id}` variant `{variant_id}`"),
            )?;
        }
        validate_display_name(&model.display_name)?;
        let adapter = crate::adapters::OvenAdapterFamily::parse(provider.adaptor.as_str())
            .ok_or(AuthoringError::Adaptor)?;
        let capabilities = model.capabilities.resolve(adapter);
        if adapter == crate::adapters::OvenAdapterFamily::Anthropic
            && (capabilities.temperature
                || capabilities.top_p
                || model.defaults.sets_sampling()
                || model.variants.values().any(|variant| {
                    variant
                        .generation_options
                        .as_ref()
                        .is_some_and(PartialRequestDefaults::sets_sampling)
                }))
        {
            return Err(AuthoringError::AnthropicSampling);
        }
        validate_capabilities(&capabilities)?;
        validate_defaults(&model.defaults.resolve(), &capabilities)?;
        if let Some(ConfiguredModelDefault::Named(id)) = &model.default_variant
            && !model.variants.contains_key(id)
        {
            return Err(AuthoringError::DefaultVariant);
        }
    }
    Ok(())
}

/// OpenAI documents the 12-hour lifetime for Responses only; Chat Completions
/// and Azure OpenAI accept only 30 minutes.
pub const TWELVE_HOUR_TTL_REQUIRES_RESPONSES: &str = "ttl = \"12h\" requires the OpenAI Responses API; Chat Completions and Azure OpenAI accept only \"30m\"";

pub(crate) fn validate_provider_cache(
    cache: Option<&ProviderCacheConfig>,
    adaptor: &str,
) -> Result<(), String> {
    let Some(cache) = cache else {
        return Ok(());
    };
    let result = match adaptor {
        "anthropic" | "anthropic-compatible" => cache.anthropic().map(|_| ()),
        "aws-bedrock-converse" => cache.bedrock().map(|_| ()),
        "openai-responses" => cache.openai().map(|_| ()),
        "openai-chat" | "azure-openai-chat" | "azure-openai-responses" => {
            cache.openai().and_then(|config| {
                if config.ttl == Some(OpenAiPromptCacheTtl::TwelveHours) {
                    Err(TWELVE_HOUR_TTL_REQUIRES_RESPONSES.into())
                } else {
                    Ok(())
                }
            })
        }
        "openai-compatible" => cache.openai_compatible().map(|_| ()),
        "google-gemini" | "google-vertex-gemini" => {
            return Err("Google caching is always implicit".into());
        }
        "cohere-v2-chat" => {
            return Err(
                "the provider adaptor does not support authored cache configuration".into(),
            );
        }
        _ => return Err("unsupported adaptor".into()),
    };
    result.map_err(|error| format!("invalid cache config for `{adaptor}`: {error}"))
}

fn validate_display_name(value: &str) -> Result<(), AuthoringError> {
    if value.is_empty()
        || value.len() > 512
        || value.trim().is_empty()
        || value.chars().any(char::is_control)
    {
        Err(AuthoringError::DisplayName)
    } else {
        Ok(())
    }
}

fn validate_capabilities(value: &ModelCapabilities) -> Result<(), AuthoringError> {
    if value.input.is_empty()
        || value.output.is_empty()
        || value.context_tokens == 0
        || value.output_tokens == 0
        || value.output_tokens > value.context_tokens
        || value
            .input_tokens
            .is_some_and(|input| input == 0 || input > value.context_tokens)
        || value.parallel_tool_calls && !value.tool_calling
        || value.compaction != CompactionCapability::Unsupported
    {
        return Err(AuthoringError::Capabilities);
    }
    for kind in [
        MediaKind::Image,
        MediaKind::Audio,
        MediaKind::Pdf,
        MediaKind::Video,
    ] {
        let modality = match kind {
            MediaKind::Image => Modality::Image,
            MediaKind::Audio => Modality::Audio,
            MediaKind::Pdf => Modality::Pdf,
            MediaKind::Video => Modality::Video,
        };
        let declared = value.input.contains(&modality);
        let media = value.media.get(&kind);
        if value.output.contains(&modality)
            || declared != media.is_some()
            || media
                .is_some_and(|m| m.mime_types.is_empty() || m.max_bytes == 0 || m.max_count == 0)
        {
            return Err(AuthoringError::Capabilities);
        }
    }
    Ok(())
}

fn validate_defaults(
    value: &RequestDefaults,
    capabilities: &ModelCapabilities,
) -> Result<(), AuthoringError> {
    if value
        .max_output_tokens
        .is_some_and(|n| n == 0 || n > capabilities.output_tokens)
        || value.temperature.is_some() && !capabilities.temperature
        || value.top_p.is_some() && !capabilities.top_p
        || value.seed.is_some() && !capabilities.seed
        || value.tool_choice.is_some() && !capabilities.tool_calling
    {
        Err(AuthoringError::Defaults)
    } else {
        Ok(())
    }
}

fn validate_auth_shape(auth: &AuthDefinition, adaptor: &str) -> Result<(), AuthoringError> {
    let method = auth.method.as_str();
    let allowed: BTreeSet<&str> = match adaptor {
        "openai-compatible" => ["bearer-api-key-v1", "api-key-header-v1", "no-auth-v1"]
            .into_iter()
            .collect(),
        "openai-chat" | "openai-responses" => {
            ["bearer-api-key-v1", "no-auth-v1"].into_iter().collect()
        }
        "anthropic" | "anthropic-compatible" => ["anthropic-api-key-v1"].into_iter().collect(),
        "google-gemini" => ["google-api-key-header-v1"].into_iter().collect(),
        "google-vertex-gemini" => ["oauth-access-token-v1"].into_iter().collect(),
        "aws-bedrock-converse" => ["aws-sigv4-credentials-v1"].into_iter().collect(),
        "azure-openai-chat" | "azure-openai-responses" => {
            ["azure-api-key-v1"].into_iter().collect()
        }
        "cohere-v2-chat" => ["bearer-api-key-v1"].into_iter().collect(),
        _ => return Err(AuthoringError::Adaptor),
    };
    if !allowed.contains(method) {
        return Err(AuthoringError::AuthMethod);
    }
    let fields: BTreeSet<&str> = auth.values.keys().map(AuthFieldName::as_str).collect();
    let exact = match method {
        "no-auth-v1" => fields.is_empty() && auth.parameters.is_empty(),
        "bearer-api-key-v1"
        | "anthropic-api-key-v1"
        | "google-api-key-header-v1"
        | "azure-api-key-v1" => fields == BTreeSet::from(["api_key"]) && auth.parameters.is_empty(),
        "oauth-access-token-v1" => {
            fields == BTreeSet::from(["access_token"]) && auth.parameters.is_empty()
        }
        "api-key-header-v1" => {
            fields == BTreeSet::from(["api_key"])
                && auth.parameters.len() == 1
                && auth
                    .parameters
                    .get(&AuthParameterId::new("header_name").expect("static id"))
                    .is_some_and(|v| matches!(v.as_str(), "x-api-key" | "api-key"))
        }
        "aws-sigv4-credentials-v1" => {
            (fields == BTreeSet::from(["access_key_id", "secret_access_key"])
                || fields
                    == BTreeSet::from(["access_key_id", "secret_access_key", "session_token"]))
                && auth.parameters.is_empty()
        }
        _ => false,
    };
    if exact {
        Ok(())
    } else {
        Err(AuthoringError::AuthShape)
    }
}

pub fn validate_header_ownership(
    headers: &BTreeMap<HeaderName, SafeStaticHeaderValue>,
    scope: impl Into<String>,
) -> Result<(), AuthoringError> {
    const TRANSPORT_OWNED: &[&str] = &[
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "proxy-authorization",
    ];
    const PROTOCOL_OWNED: &[&str] = &[
        "accept",
        "content-type",
        "anthropic-version",
        "anthropic-beta",
    ];
    let scope = scope.into();
    for name in headers.keys() {
        let owner = if TRANSPORT_OWNED.contains(&name.as_str()) {
            Some("HTTP transport")
        } else if PROTOCOL_OWNED.contains(&name.as_str()) || name.as_str().starts_with("x-amz-") {
            Some("protocol adapter")
        } else {
            None
        };
        if let Some(owner) = owner {
            return Err(AuthoringError::HeaderOwned {
                scope,
                header: name.as_str().to_owned(),
                owner,
            });
        }
    }
    Ok(())
}

pub fn deserialize_headers<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<HeaderName, SafeStaticHeaderValue>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Visitor;
    impl<'de> de::Visitor<'de> for Visitor {
        type Value = BTreeMap<HeaderName, SafeStaticHeaderValue>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded static header map")
        }
        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: de::MapAccess<'de>,
        {
            let mut result = BTreeMap::new();
            let mut aggregate = 0usize;
            while let Some((name, value)) = map.next_entry::<HeaderName, SafeStaticHeaderValue>()? {
                aggregate = aggregate.saturating_add(name.as_str().len() + value.as_str().len());
                if result.len() == MAX_HEADER_ENTRIES || aggregate > MAX_HEADER_AGGREGATE_BYTES {
                    return Err(de::Error::custom("static header limits exceeded"));
                }
                if result.insert(name, value).is_some() {
                    return Err(de::Error::custom("duplicate case-insensitive header name"));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Visitor)
}

fn deserialize_optional_model_headers<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<HeaderName, SafeStaticHeaderValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_headers(deserializer).map(Some)
}

pub fn validate_header_limits(
    headers: &BTreeMap<HeaderName, SafeStaticHeaderValue>,
) -> Result<(), AuthoringError> {
    let aggregate = headers.iter().fold(0usize, |total, (name, value)| {
        total.saturating_add(name.as_str().len() + value.as_str().len())
    });
    if headers.len() > MAX_HEADER_ENTRIES || aggregate > MAX_HEADER_AGGREGATE_BYTES {
        Err(AuthoringError::HeaderLimits)
    } else {
        Ok(())
    }
}

const fn yes() -> bool {
    true
}

#[derive(Clone, Debug, thiserror::Error, Eq, PartialEq)]
pub enum AuthoringError {
    #[error("secret values must be nonempty")]
    EmptySecret,
    #[error("invalid endpoint URL")]
    Endpoint,
    #[error("invalid setup value")]
    SetupValue,
    #[error("invalid safe auth parameter")]
    AuthParameter,
    #[error("invalid static header name")]
    HeaderName,
    #[error("invalid static header value")]
    HeaderValue,
    #[error("api_key and auth_override are mutually exclusive")]
    AuthConflict,
    #[error(
        "`source = \"chatgpt\"` is the built-in ChatGPT provider: use it for `[providers.chatgpt]`, and only there"
    )]
    ChatGptSource,
    #[error(
        "ChatGPT is signed in, not configured: `[providers.chatgpt]` accepts only `headers` and `models`; sign in with /connect or `cookie connect chatgpt`"
    )]
    ChatGptFields,
    #[error("authored non-loopback base_url requires same-definition auth")]
    BaseUrlWithoutAuth,
    #[error("authored base_url is forbidden by this provider recipe")]
    BaseUrlForbidden,
    #[error("api_key is ambiguous for this provider recipe")]
    AmbiguousApiKey,
    #[error("invalid managed setup fields")]
    SetupShape,
    #[error("custom models must be nonempty")]
    EmptyModels,
    #[error("invalid display name")]
    DisplayName,
    #[error(
        "invalid model capabilities; tool_calling = false requires parallel_tool_calls = false"
    )]
    Capabilities,
    #[error("invalid request defaults")]
    Defaults,
    #[error(
        "the `anthropic` adaptor sends Anthropic API version 2026-10-21, which rejects temperature and top_p: set capabilities temperature = false and top_p = false and remove them from generation_options, or use the `anthropic-compatible` adaptor, which sends 2023-06-01"
    )]
    AnthropicSampling,
    #[error("invalid adaptor-specific model options")]
    Options,
    #[error("default variant does not name an authored variant")]
    DefaultVariant,
    #[error("unsupported adaptor")]
    Adaptor,
    #[error("unsupported auth method")]
    AuthMethod,
    #[error("invalid auth parameter or credential fields")]
    AuthShape,
    #[error("{scope} header `{header}` is owned by the {owner}")]
    HeaderOwned {
        scope: String,
        header: String,
        owner: &'static str,
    },
    #[error("static header limits exceeded")]
    HeaderLimits,
    #[error("{0}")]
    Cache(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anthropic_compatible_provider(method: &str) -> CustomProvider {
        CustomProvider {
            endpoint: EndpointUrl::new("https://api.example.invalid/v1").expect("valid endpoint"),
            adaptor: AdapterId::new("anthropic-compatible").expect("valid adaptor ID"),
            cache: None,
            setup: BTreeMap::new(),
            auth: AuthDefinition {
                method: AuthMethodId::new(method).expect("valid auth method ID"),
                parameters: BTreeMap::new(),
                values: BTreeMap::from([(
                    AuthFieldName::new("api_key").expect("valid auth field name"),
                    SecretString::new("secret").expect("nonempty secret"),
                )]),
            },
            headers: BTreeMap::new(),
            models: BTreeMap::new(),
        }
    }

    #[test]
    fn anthropic_compatible_accepts_only_anthropic_api_key_auth() {
        let supported = anthropic_compatible_provider("anthropic-api-key-v1");
        assert_eq!(
            validate_auth_shape(&supported.auth, supported.adaptor.as_str()),
            Ok(())
        );
        let unsupported = anthropic_compatible_provider("bearer-api-key-v1");
        assert_eq!(
            validate_auth_shape(&unsupported.auth, unsupported.adaptor.as_str()),
            Err(AuthoringError::AuthMethod)
        );
    }

    fn cache(value: serde_json::Value) -> ProviderCacheConfig {
        serde_json::from_value(value).expect("valid provider cache envelope")
    }

    #[test]
    fn provider_cache_shapes_are_validated_against_adaptors() {
        let cases = [
            (
                "anthropic",
                serde_json::json!({"system":"1h","tools":"1h","rolling":"5m"}),
            ),
            (
                "aws-bedrock-converse",
                serde_json::json!({"system":"5m","tools":"5m","rolling":"off"}),
            ),
            (
                "openai-responses",
                serde_json::json!({"mode":"explicit","ttl":"30m","system":true}),
            ),
            (
                "openai-compatible",
                serde_json::json!({"prompt_cache_key":"tenant-${session_id}"}),
            ),
        ];
        for (adaptor, value) in cases {
            assert_eq!(
                validate_provider_cache(Some(&cache(value)), adaptor),
                Ok(())
            );
        }

        let error = validate_provider_cache(
            Some(&cache(serde_json::json!({"system":"1h"}))),
            "openai-chat",
        )
        .unwrap_err();
        assert!(error.contains("1h"), "{error}");
        let error = validate_provider_cache(
            Some(&cache(serde_json::json!({"system":true}))),
            "anthropic",
        )
        .unwrap_err();
        assert!(error.contains("boolean"), "{error}");
        assert_eq!(
            validate_provider_cache(Some(&cache(serde_json::json!({}))), "google-gemini"),
            Err("Google caching is always implicit".into())
        );
    }

    #[test]
    fn twelve_hour_openai_ttl_is_accepted_only_for_responses() {
        let twelve = || cache(serde_json::json!({"ttl":"12h","system":true}));
        assert_eq!(
            validate_provider_cache(Some(&twelve()), "openai-responses"),
            Ok(())
        );
        for adaptor in ["openai-chat", "azure-openai-chat", "azure-openai-responses"] {
            let error = validate_provider_cache(Some(&twelve()), adaptor).unwrap_err();
            assert!(error.contains("Responses"), "{adaptor}: {error}");
            assert_eq!(
                validate_provider_cache(Some(&cache(serde_json::json!({"ttl":"30m"}))), adaptor),
                Ok(())
            );
        }
    }

    #[test]
    fn openai_retention_cannot_combine_with_gpt_5_6_controls() {
        for controls in [
            serde_json::json!({"mode":"explicit"}),
            serde_json::json!({"ttl":"30m"}),
            serde_json::json!({"system":true}),
            serde_json::json!({"rolling":true}),
        ] {
            let mut value = controls.clone();
            value["prompt_cache_retention"] = serde_json::json!("24h");
            let error =
                validate_provider_cache(Some(&cache(value)), "openai-responses").unwrap_err();
            assert!(
                error.contains("prompt_cache_retention"),
                "{controls}: {error}"
            );
        }
        assert_eq!(
            validate_provider_cache(
                Some(&cache(serde_json::json!({"prompt_cache_retention":"24h"}))),
                "openai-chat"
            ),
            Ok(())
        );
    }

    #[test]
    fn provider_cache_removed_and_unknown_fields_are_rejected() {
        for value in [
            serde_json::json!({"enabled":false}),
            serde_json::json!({"messages":[]}),
            serde_json::json!({"unknown":true}),
        ] {
            assert!(serde_json::from_value::<ProviderCacheConfig>(value).is_err());
        }
        let error = validate_provider_cache(
            Some(&cache(serde_json::json!({"prompt_cache_key":"x"}))),
            "openai-chat",
        )
        .unwrap_err();
        assert!(error.contains("prompt_cache_key"), "{error}");
    }

    #[test]
    fn compatible_prompt_cache_key_accepts_default_disable_and_session_template() {
        for value in [
            serde_json::json!({}),
            serde_json::json!({"prompt_cache_key":""}),
            serde_json::json!({"prompt_cache_key":"prefix-${session_id}"}),
        ] {
            assert_eq!(
                validate_provider_cache(Some(&cache(value)), "openai-compatible"),
                Ok(())
            );
        }
        let error = validate_provider_cache(
            Some(&cache(serde_json::json!({"prompt_cache_key":"${other}"}))),
            "openai-compatible",
        )
        .unwrap_err();
        assert!(error.contains("${session_id}"), "{error}");
    }
}
