use std::{collections::BTreeMap, time::Duration};

use cookie_agent_identity::{ConfiguredVariantRef, ModelKey, ProviderId};
pub use cookie_agent_models::catalog::PicoUsdPerMillion;
use cookie_agent_models::{
    AuthDefinition, EndpointUrl, HeaderName, ProviderDefinition, SafeStaticHeaderValue,
    deserialize_headers, validate_header_limits, validate_header_ownership,
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use cookie_agent_protocol::runtime_protocol::{
    ProcessSettings, ShellCapture, ShellEnvironmentSettings, SystemdScopes,
};

use crate::ConfigError;
use crate::toml_values::{SensitiveProviderValues, zeroize_toml_value};
use zeroize::Zeroize;

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 7419;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerConfig>,
    /// How long a server stays connected after the last session that wants
    /// it stops wanting it (`docs/site/specs/session-tool-groups.md`
    /// section 10).
    #[serde(default)]
    pub idle_stop_after: Option<McpIdleStop>,
}

/// `[mcp] idle_stop_after`: a duration such as `"10m"`, or a number of
/// seconds; zero or less keeps servers connected once started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct McpIdleStop(pub Option<Duration>);

impl Default for McpIdleStop {
    fn default() -> Self {
        Self(Some(Duration::from_secs(10 * 60)))
    }
}

impl<'de> Deserialize<'de> for McpIdleStop {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Seconds(i64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Seconds(seconds) => Ok(Self(
                u64::try_from(seconds)
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .map(Duration::from_secs),
            )),
            Raw::Text(text) if text.trim_start().starts_with('-') => Ok(Self(None)),
            Raw::Text(text) => parse_duration(text.trim())
                .map(|duration| Self((!duration.is_zero()).then_some(duration)))
                .ok_or_else(|| {
                    serde::de::Error::custom(
                        "idle_stop_after must be an integer followed by ms, s, m, h, or d, \
                         or a number of seconds",
                    )
                }),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct PluginsConfig {
    #[serde(flatten)]
    pub plugins: IndexMap<String, PluginConfig>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfig {
    /// The program and its arguments.
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub producer_messaging: bool,
    #[serde(default = "default_plugin_interception_timeout_ms")]
    pub interception_timeout_ms: u64,
    #[serde(default = "default_plugin_startup_timeout_ms")]
    pub startup_timeout_ms: u64,
    #[serde(default = "default_plugin_shutdown_grace_ms")]
    pub shutdown_grace_ms: u64,
    /// On a model that loads deferred tools, the plugin's tools are sent up
    /// front rather than deferred.
    #[serde(default, skip_serializing_if = "is_false")]
    pub always_load: bool,
}

impl PluginConfig {
    pub(crate) fn invalid_field(&self, name: &str) -> Option<&'static str> {
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            Some("name")
        } else if self.command.first().is_none_or(String::is_empty) {
            Some("command")
        } else if self.cwd.as_ref().is_some_and(String::is_empty) {
            Some("cwd")
        } else if self.interception_timeout_ms == 0 {
            Some("interception_timeout_ms")
        } else if self.startup_timeout_ms == 0 {
            Some("startup_timeout_ms")
        } else if self.shutdown_grace_ms == 0 {
            Some("shutdown_grace_ms")
        } else {
            None
        }
    }
}

const fn default_plugin_interception_timeout_ms() -> u64 {
    2_000
}

const fn default_plugin_startup_timeout_ms() -> u64 {
    10_000
}

const fn default_plugin_shutdown_grace_ms() -> u64 {
    3_000
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "McpOAuthConfig::is_auto")]
    pub oauth: McpOAuthConfig,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub timeout_ms: Option<u64>,
    /// Where a runtime hosts the server; only runtime templates' servers
    /// (`[runtimes.<id>.mcp.servers.<name>]`) take it. `None` is
    /// [`McpServerScope::Workspace`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<McpServerScope>,
    /// Patterns over the server's own tool names (`*` any characters, `?`
    /// one character): only matching tools are published. `None` publishes
    /// every tool; present, it may not be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_tools: Option<Vec<String>>,
    /// Patterns over the server's own tool names, applied after
    /// `include_tools`: a matching tool is not published.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tools: Vec<String>,
    /// On a model that loads deferred tools, every tool of the server is
    /// sent up front rather than deferred.
    #[serde(default, skip_serializing_if = "is_false")]
    pub always_load: bool,
    /// Patterns over the server's own tool names, as `include_tools` takes
    /// them: matching tools are sent up front rather than deferred.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_load_tools: Vec<String>,
    /// Whether the `instructions` the server sends when it connects are its
    /// summary in deferred tool announcements; `false` leaves them out.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub instructions: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(value: &bool) -> bool {
    *value
}

/// `scope` of a runtime template's MCP server.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerScope {
    /// One process per runtime, started when the runtime initializes and
    /// shared by every workspace it opens.
    Runtime,
    /// One process per workspace instance, started when it opens.
    #[default]
    Workspace,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthSettings {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub client_metadata_url: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for McpOAuthSettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpOAuthSettings")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("client_metadata_url", &self.client_metadata_url)
            .field("scopes", &self.scopes)
            .finish()
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
pub enum McpOAuthConfig {
    #[default]
    Auto,
    Enabled,
    Disabled,
    Settings(McpOAuthSettings),
}

impl McpOAuthConfig {
    #[must_use]
    pub const fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    #[must_use]
    pub const fn enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    #[must_use]
    pub fn settings(&self) -> McpOAuthSettings {
        match self {
            Self::Settings(settings) => settings.clone(),
            Self::Auto | Self::Enabled | Self::Disabled => McpOAuthSettings::default(),
        }
    }
}

impl std::fmt::Debug for McpOAuthConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => formatter.write_str("Auto"),
            Self::Enabled => formatter.write_str("Enabled"),
            Self::Disabled => formatter.write_str("Disabled"),
            Self::Settings(settings) => formatter
                .debug_struct("Settings")
                .field("client_id", &settings.client_id)
                .field(
                    "client_secret",
                    &settings.client_secret.as_ref().map(|_| "[REDACTED]"),
                )
                .field("client_metadata_url", &settings.client_metadata_url)
                .field("scopes", &settings.scopes)
                .finish(),
        }
    }
}

impl Serialize for McpOAuthConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Auto | Self::Enabled => serializer.serialize_bool(true),
            Self::Disabled => serializer.serialize_bool(false),
            Self::Settings(settings) => settings.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for McpOAuthConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OAuthValue {
            Bool(bool),
            Settings(McpOAuthSettings),
        }

        Ok(match OAuthValue::deserialize(deserializer)? {
            OAuthValue::Bool(true) => Self::Enabled,
            OAuthValue::Bool(false) => Self::Disabled,
            OAuthValue::Settings(settings) => Self::Settings(settings),
        })
    }
}

impl McpServerConfig {
    /// Where a runtime hosts the server.
    #[must_use]
    pub fn hosted_scope(&self) -> McpServerScope {
        self.scope.unwrap_or_default()
    }

    /// [`Self::validate`] for a top-level `[mcp.servers.<name>]` server,
    /// which the global runtime hosts once per daemon: it takes no `scope`.
    pub fn validate_top_level(&self, name: &str) -> Result<(), ConfigError> {
        self.validate(name)?;
        if self.scope.is_some() {
            return Err(ConfigError::McpServer {
                server: name.to_owned(),
                reason: "`scope` applies only to a runtime template's servers \
                         ([runtimes.<id>.mcp.servers.<name>]); a top-level [mcp] server \
                         already runs once, in the daemon's global runtime"
                    .into(),
            });
        }
        Ok(())
    }

    /// Whether the tool the server lists as `tool` is published: it matches
    /// `include_tools` (every tool when that is absent) and no
    /// `exclude_tools` pattern.
    #[must_use]
    pub fn publishes_tool(&self, tool: &str) -> bool {
        let matches = |pattern: &String| crate::simple_wildcard_match(pattern, tool);
        self.include_tools
            .as_ref()
            .is_none_or(|include| include.iter().any(matches))
            && !self.exclude_tools.iter().any(matches)
    }

    /// Whether the tool the server lists as `tool` is sent up front on a
    /// model that loads deferred tools: `always_load`, or a matching
    /// `always_load_tools` pattern.
    #[must_use]
    pub fn always_loads_tool(&self, tool: &str) -> bool {
        self.always_load
            || self
                .always_load_tools
                .iter()
                .any(|pattern| crate::simple_wildcard_match(pattern, tool))
    }

    pub fn validate(&self, name: &str) -> Result<(), ConfigError> {
        if self.include_tools.as_ref().is_some_and(Vec::is_empty) {
            return Err(ConfigError::McpServer {
                server: name.to_owned(),
                reason: "`include_tools` is empty, so the server would publish no tool; \
                         remove it to publish every tool"
                    .into(),
            });
        }
        if self
            .include_tools
            .iter()
            .flatten()
            .chain(&self.exclude_tools)
            .chain(&self.always_load_tools)
            .any(String::is_empty)
        {
            return Err(ConfigError::McpServer {
                server: name.to_owned(),
                reason: "`include_tools`, `exclude_tools`, and `always_load_tools` patterns \
                         may not be empty"
                    .into(),
            });
        }
        let invalid_name =
            name.is_empty() || name.len() > 128 || name.chars().any(char::is_control);
        let transport_count = usize::from(self.command.is_some()) + usize::from(self.url.is_some());
        let invalid_stdio = self.command.as_ref().is_some_and(String::is_empty)
            || self.cwd.as_ref().is_some_and(String::is_empty);
        let invalid_remote = self.url.as_ref().is_some_and(|url| {
            url::Url::parse(url)
                .map(|parsed| !matches!(parsed.scheme(), "http" | "https"))
                .unwrap_or(true)
        });
        let mixed = self.command.is_some() && (!self.headers.is_empty() || !self.oauth.is_auto())
            || self.url.is_some()
                && (!self.args.is_empty() || !self.env.is_empty() || self.cwd.is_some());
        let invalid_oauth = match &self.oauth {
            McpOAuthConfig::Settings(settings) => {
                settings.client_id.as_ref().is_some_and(String::is_empty)
                    || settings
                        .client_secret
                        .as_ref()
                        .is_some_and(String::is_empty)
                    || settings.client_secret.is_some() && settings.client_id.is_none()
                    || settings.scopes.iter().any(String::is_empty)
                    || settings.client_metadata_url.as_ref().is_some_and(|value| {
                        url::Url::parse(value)
                            .map(|url| {
                                url.scheme() != "https"
                                    || url.host_str().is_none()
                                    || url.path() == "/"
                            })
                            .unwrap_or(true)
                    })
            }
            McpOAuthConfig::Auto | McpOAuthConfig::Enabled | McpOAuthConfig::Disabled => false,
        };
        if invalid_name
            || transport_count != 1
            || invalid_stdio
            || invalid_remote
            || mixed
            || invalid_oauth
            || self.timeout_ms == Some(0)
        {
            return Err(ConfigError::McpServer {
                server: name.to_owned(),
                reason: "configure exactly one of command or url; stdio-only and remote-only fields may not be mixed; OAuth client settings must be valid; and timeout_ms must be positive".into(),
            });
        }
        Ok(())
    }
}

/// One of the model fields: `default_model`, `small_model`, or
/// `utility_model` (`docs/site/specs/model-fallback-lists.md`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ModelField {
    Default,
    Small,
    Utility,
}

impl ModelField {
    pub const ALL: [Self; 3] = [Self::Default, Self::Small, Self::Utility];

    /// The field's name in `config.toml`: `default_model`, `small_model`, or
    /// `utility_model`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default_model",
            Self::Small => "small_model",
            Self::Utility => "utility_model",
        }
    }

    /// The variable naming the field: `${default_model}`, `${small_model}`,
    /// or `${utility_model}`.
    #[must_use]
    pub const fn expression(self) -> &'static str {
        match self {
            Self::Default => crate::agents::DEFAULT_MODEL_EXPRESSION,
            Self::Small => crate::agents::SMALL_MODEL_EXPRESSION,
            Self::Utility => crate::agents::UTILITY_MODEL_EXPRESSION,
        }
    }

    /// The field named `name` (`default_model`, ...).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    fn from_expression(expression: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|field| field.expression() == expression)
    }
}

/// The model of a model field's entry: a model key, or another model field
/// by its variable (`${small_model}`), whose models it stands for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfiguredModelRef {
    Model(ModelKey),
    Field(ModelField),
}

impl std::str::FromStr for ConfiguredModelRef {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if let Some(field) = ModelField::from_expression(value) {
            return Ok(Self::Field(field));
        }
        if value == crate::agents::PARENT_MODEL_EXPRESSION {
            return Err(format!(
                "`{value}` names a model only in an agent document's `models`"
            ));
        }
        if value.starts_with("${") {
            return Err(format!(
                "unknown variable `{value}`; expected a model key, `${{default_model}}`, `${{small_model}}`, or `${{utility_model}}`"
            ));
        }
        value
            .parse::<ModelKey>()
            .map(Self::Model)
            .map_err(|error| error.to_string())
    }
}

impl std::fmt::Display for ConfiguredModelRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Model(model) => model.fmt(formatter),
            Self::Field(field) => formatter.write_str(field.expression()),
        }
    }
}

/// One entry of a model field: a model key string (`"provider/model"`, its
/// default variant) or a field's variable, or a table `{ model, variant }`.
/// Whether a model is available is a runtime matter; only the key's grammar
/// is checked here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfiguredModel {
    pub model: ConfiguredModelRef,
    /// `None` means the model's default variant; `base` its base variant.
    /// On a field's variable, the variant of each of its models that has
    /// none of its own and has a variant of this name.
    pub variant: Option<ConfiguredVariantRef>,
}

impl ConfiguredModel {
    /// `model` with its default variant.
    #[must_use]
    pub const fn model(model: ModelKey) -> Self {
        Self {
            model: ConfiguredModelRef::Model(model),
            variant: None,
        }
    }
}

impl Serialize for ConfiguredModel {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        match &self.variant {
            None => serializer.collect_str(&self.model),
            Some(variant) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("model", &self.model.to_string())?;
                map.serialize_entry("variant", variant)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for ConfiguredModel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(ConfiguredModelVisitor)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredModelTable {
    model: String,
    #[serde(default)]
    variant: Option<ConfiguredVariantRef>,
}

impl ConfiguredModelTable {
    fn decode<E: serde::de::Error>(self) -> Result<ConfiguredModel, E> {
        Ok(ConfiguredModel {
            model: self.model.parse().map_err(E::custom)?,
            variant: self.variant,
        })
    }
}

struct ConfiguredModelVisitor;

impl<'de> serde::de::Visitor<'de> for ConfiguredModelVisitor {
    type Value = ConfiguredModel;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a model key, a model field's variable, or a table { model, variant }")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(ConfiguredModel {
            model: value.parse().map_err(E::custom)?,
            variant: None,
        })
    }

    fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        ConfiguredModelTable::deserialize(serde::de::value::MapAccessDeserializer::new(map))?
            .decode()
    }
}

/// The most entries a model field's list may hold.
pub const MAX_CONFIGURED_MODELS: usize = 32;

/// The value of `default_model`, `small_model`, or `utility_model`: one
/// entry, or a nonempty fallback list of them, in order
/// (`docs/site/specs/model-fallback-lists.md`). A list of one is written
/// back as the entry alone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfiguredModels(Vec<ConfiguredModel>);

impl ConfiguredModels {
    /// `entries` as a field's value; `None` when empty or longer than
    /// [`MAX_CONFIGURED_MODELS`].
    #[must_use]
    pub fn new(entries: Vec<ConfiguredModel>) -> Option<Self> {
        (!entries.is_empty() && entries.len() <= MAX_CONFIGURED_MODELS).then_some(Self(entries))
    }

    /// The one entry `entry`.
    #[must_use]
    pub fn single(entry: ConfiguredModel) -> Self {
        Self(vec![entry])
    }

    /// The entries in order; never empty.
    #[must_use]
    pub fn entries(&self) -> &[ConfiguredModel] {
        &self.0
    }
}

impl Serialize for ConfiguredModels {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self.0.as_slice() {
            [entry] => entry.serialize(serializer),
            entries => entries.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ConfiguredModels {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = ConfiguredModels;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(
                    "a model key, a model field's variable, a table { model, variant }, or a nonempty list of them",
                )
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                ConfiguredModelVisitor
                    .visit_str(value)
                    .map(ConfiguredModels::single)
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                ConfiguredModelVisitor
                    .visit_map(map)
                    .map(ConfiguredModels::single)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element::<ConfiguredModel>()? {
                    if entries.len() == MAX_CONFIGURED_MODELS {
                        return Err(serde::de::Error::custom(format!(
                            "a model list holds at most {MAX_CONFIGURED_MODELS} entries"
                        )));
                    }
                    entries.push(entry);
                }
                ConfiguredModels::new(entries)
                    .ok_or_else(|| serde::de::Error::custom("a model list must not be empty"))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// The decoded settings tables of `config.toml`: one field per settings table
/// (for example `[messaging]` → [`EngineConfig::messaging`]). `[mcp]` and
/// `[plugins]` decode separately onto [`crate::LoadedConfiguration`]. Exposed
/// on [`crate::LoadedConfiguration::runtime`].
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    /// `default_model`: the models agent documents reach as
    /// `${default_model}`.
    #[serde(default)]
    pub default_model: Option<ConfiguredModels>,
    /// `small_model`: the models agent documents reach as
    /// `${small_model}`, for subagents that carry out work.
    #[serde(default)]
    pub small_model: Option<ConfiguredModels>,
    /// `utility_model`: the models agent documents reach as
    /// `${utility_model}`, for the internal approval and title agents.
    #[serde(default)]
    pub utility_model: Option<ConfiguredModels>,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub update: UpdateConfig,
    #[serde(default)]
    pub usage: UsageConfig,
    #[serde(default)]
    pub tool_output: ToolOutputConfig,
    #[serde(default)]
    pub subagent_output: SubagentOutputConfig,
    #[serde(default)]
    pub agent_md: AgentMdConfig,
    #[serde(default)]
    pub loop_warning: LoopWarningConfig,
    #[serde(default)]
    pub approval: ApprovalConfig,
    #[serde(default)]
    pub model_retry: ModelRetryConfig,
    /// `[model_diagnostics]`: optional private capture of failed requests.
    #[serde(default)]
    pub model_diagnostics: ModelDiagnosticsConfig,
    #[serde(default)]
    pub context_compaction: ContextCompactionConfig,
    #[serde(default)]
    pub session_title: SessionTitleConfig,
    #[serde(default)]
    pub delegation: DelegationConfig,
    #[serde(default)]
    pub messaging: MessagingConfig,
    #[serde(default)]
    pub producers: ProducersConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub cron: CronConfig,
    /// `[deferred_tools]`: the built-in tool groups sent up front instead of
    /// deferred.
    #[serde(default)]
    pub deferred_tools: DeferredToolsConfig,
    #[serde(default)]
    pub notifications: NotificationsConfig,
    /// `[shell_environment]`: how runtimes capture the user's shell
    /// environment, for every runtime unless its own table overrides it.
    #[serde(default)]
    pub shell_environment: ShellEnvironmentConfig,
    /// `[processes]`: how runtimes start the processes agents run, for
    /// every runtime unless its own table overrides it.
    #[serde(default)]
    pub processes: ProcessesConfig,
    #[serde(default)]
    pub acp: AcpConfig,
    /// `[skills]`: the official skills.
    #[serde(default)]
    pub skills: SkillsConfig,
    /// `[agents]`: the official agents and the default agent.
    #[serde(default)]
    pub agents: AgentsConfig,
    /// `[transfer]`: the `transfer` tool's limit.
    #[serde(default)]
    pub transfer: TransferConfig,
    /// `[restart_recovery]`: what happens to sessions a daemon restart cut
    /// off.
    #[serde(default)]
    pub restart_recovery: RestartRecoveryConfig,
    /// `[sessions]`: archiving sessions automatically
    /// (`docs/site/specs/large-sessions.md` section 3.3).
    pub sessions: SessionsConfig,
    /// `[mcp] idle_stop_after`: how long an MCP server no session wants
    /// stays connected; `None` keeps it.
    #[serde(skip)]
    pub mcp_idle_stop_after: McpIdleStop,
    /// `[public]`: the public address and the public-only listener.
    #[serde(default)]
    pub public: PublicConfig,
    /// `[share]`: public share links to assets.
    #[serde(default)]
    pub share: ShareConfig,
    /// `[webhooks]`: incoming webhooks.
    #[serde(default)]
    pub webhooks: WebhooksConfig,
    /// `[speech]`: voice input's transcription backends; absent, voice
    /// input is off.
    #[serde(default)]
    pub speech: Option<SpeechConfig>,
    #[serde(skip)]
    pub pricing: PricingConfig,
    /// Each model's authored `cache_ttl`: zero is a cache that never
    /// expires (`docs/site/specs/cache-aware-idle.md` section 4.1).
    #[serde(skip)]
    pub model_cache_ttls: BTreeMap<ModelKey, Duration>,
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: BTreeMap<HeaderName, SafeStaticHeaderValue>,
    #[serde(default)]
    pub providers: BTreeMap<ProviderId, ProviderDefinition>,
}

impl EngineConfig {
    /// The value of the model field `field`, when set.
    #[must_use]
    pub const fn model_field(&self, field: ModelField) -> Option<&ConfiguredModels> {
        match field {
            ModelField::Default => self.default_model.as_ref(),
            ModelField::Small => self.small_model.as_ref(),
            ModelField::Utility => self.utility_model.as_ref(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawRuntimeLayer {
    pub(crate) default_model: Option<ConfiguredModels>,
    pub(crate) small_model: Option<ConfiguredModels>,
    pub(crate) utility_model: Option<ConfiguredModels>,
    pub(crate) server: Option<ServerConfig>,
    pub(crate) update: Option<UpdateConfig>,
    pub(crate) usage: Option<UsageConfig>,
    pub(crate) tool_output: Option<ToolOutputConfig>,
    pub(crate) subagent_output: Option<SubagentOutputConfig>,
    pub(crate) agent_md: Option<AgentMdConfig>,
    pub(crate) loop_warning: Option<LoopWarningConfig>,
    pub(crate) approval: Option<ApprovalConfig>,
    pub(crate) model_retry: Option<ModelRetryConfig>,
    pub(crate) model_diagnostics: Option<ModelDiagnosticsConfig>,
    pub(crate) context_compaction: Option<ContextCompactionConfig>,
    pub(crate) session_title: Option<SessionTitleConfig>,
    pub(crate) delegation: Option<DelegationConfig>,
    pub(crate) messaging: Option<MessagingConfig>,
    pub(crate) producers: Option<ProducersConfig>,
    pub(crate) memory: Option<MemoryConfig>,
    pub(crate) cron: Option<CronConfig>,
    pub(crate) deferred_tools: Option<DeferredToolsConfig>,
    pub(crate) notifications: Option<NotificationsConfig>,
    pub(crate) shell_environment: Option<ShellEnvironmentConfig>,
    pub(crate) processes: Option<ProcessesConfig>,
    pub(crate) acp: Option<AcpConfig>,
    pub(crate) skills: Option<SkillsConfig>,
    pub(crate) agents: Option<AgentsConfig>,
    pub(crate) transfer: Option<TransferConfig>,
    pub(crate) restart_recovery: Option<RestartRecoveryConfig>,
    pub(crate) sessions: Option<SessionsConfig>,
    pub(crate) public: Option<PublicConfig>,
    pub(crate) share: Option<ShareConfig>,
    pub(crate) webhooks: Option<WebhooksConfig>,
    pub(crate) speech: Option<SpeechConfig>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_optional_headers")]
    pub(crate) headers: Option<BTreeMap<HeaderName, SafeStaticHeaderValue>>,
    pub(crate) mcp: Option<McpConfig>,
    pub(crate) plugins: Option<PluginsConfig>,
    pub(crate) runtimes: Option<BTreeMap<String, crate::runtime_templates::RawRuntimeTemplate>>,
    #[serde(default)]
    pub(crate) providers: SensitiveProviderValues,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelDiagnosticsConfig {
    #[serde(default)]
    pub capture_failed_requests: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelRetryConfig {
    #[serde(default = "default_standard_retries")]
    pub standard_retries: i64,
    #[serde(default = "default_overload_retries")]
    pub overload_retries: i64,
    #[serde(default = "default_backoff_ceiling_ms")]
    pub backoff_ceiling_ms: u64,
}

impl Default for ModelRetryConfig {
    fn default() -> Self {
        Self {
            standard_retries: default_standard_retries(),
            overload_retries: default_overload_retries(),
            backoff_ceiling_ms: default_backoff_ceiling_ms(),
        }
    }
}

const fn default_standard_retries() -> i64 {
    3
}

const fn default_overload_retries() -> i64 {
    5
}

const fn default_backoff_ceiling_ms() -> u64 {
    60_000
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PricingConfig {
    #[serde(default)]
    pub models: BTreeMap<ModelKey, ModelPricing>,
}

pub use cookie_agent_models::authoring::ModelPricing;

impl Drop for RawRuntimeLayer {
    fn drop(&mut self) {
        if let Some(server) = &mut self.server {
            server.host.zeroize();
        }
        for value in self.providers.values_mut() {
            zeroize_toml_value(value.value_mut());
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// The daemon's bearer token: 43 base64url characters. Clients and
    /// runtimes on this machine read it from here; the daemon writes a fresh
    /// one here when there is none.
    #[serde(default)]
    pub token: Option<String>,
    /// The token dial-in runtimes present instead of `token`, which gives
    /// them `/runtime` and nothing else: 43 base64url characters, unlike
    /// `token`. Runtimes on this machine read it from here; the daemon
    /// writes a fresh one here when there is none
    /// (`docs/site/specs/runtime-token.md`).
    #[serde(default)]
    pub runtime_token: Option<String>,
    /// The daemon clients and runtimes on this machine connect to: a `ws://`
    /// or `wss://` URL ending in `/ws`. The daemon itself ignores it.
    #[serde(default)]
    pub url: Option<String>,
    /// Where the daemon's web page can be reached, such as a tunnel's
    /// address: an `http://` or `https://` URL. The daemon reads it and
    /// tells clients in the handshake, which build links into the page from
    /// it (`docs/site/specs/assets.md` section 9).
    #[serde(default)]
    pub page_url: Option<String>,
    /// How long a root session's tree sits unused (no event, no live tail,
    /// no pending work) before the daemon pages it out of memory. Using it
    /// again reloads it from disk.
    #[serde(
        default = "default_session_idle_eviction_after",
        deserialize_with = "deserialize_duration"
    )]
    pub session_idle_eviction_after: Duration,
}
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            token: None,
            runtime_token: None,
            url: None,
            page_url: None,
            session_idle_eviction_after: default_session_idle_eviction_after(),
        }
    }
}
const fn default_session_idle_eviction_after() -> Duration {
    Duration::from_secs(30 * 60)
}

impl ServerConfig {
    /// The daemon clients and runtimes connect to: `url`, or the daemon
    /// this configuration describes, `ws://<host>:<port>/ws`.
    #[must_use]
    pub fn client_url(&self) -> String {
        self.url.clone().unwrap_or_else(|| self.local_url())
    }

    /// The daemon this configuration describes on this machine,
    /// `ws://<host>:<port>/ws`, whatever `url` names.
    #[must_use]
    pub fn local_url(&self) -> String {
        format!("ws://{}:{}/ws", self.host, self.port)
    }
}

/// Whether `url` can be `[server] page_url`: `http://` or `https://`, a
/// host, and no credentials, query, or fragment.
#[must_use]
pub fn valid_page_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// Whether `url` names a daemon's client endpoint: `ws://` or `wss://`, a
/// host, the path `/ws`, and no credentials, query, or fragment.
#[must_use]
pub fn valid_daemon_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        matches!(url.scheme(), "ws" | "wss")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/ws"
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServerConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field(
                "runtime_token",
                &self.runtime_token.as_ref().map(|_| "<redacted>"),
            )
            .field("url", &self.url)
            .field("page_url", &self.page_url)
            .field(
                "session_idle_eviction_after",
                &self.session_idle_eviction_after,
            )
            .finish()
    }
}

/// Whether `token` is a daemon bearer token: 43 base64url characters, the
/// encoding of 32 random bytes.
#[must_use]
pub fn valid_daemon_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
fn default_host() -> String {
    DEFAULT_HOST.into()
}
const fn default_port() -> u16 {
    DEFAULT_PORT
}

/// `[update]`: read when the daemon starts.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub check: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self { check: true }
    }
}

/// `[usage]`: snapshot settings read when the persistent daemon starts.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UsageConfig {
    /// How often to save usage aggregates. Zero keeps them in memory and
    /// leaves any existing snapshot untouched.
    #[serde(
        default = "default_snapshot_interval",
        deserialize_with = "deserialize_snapshot_interval"
    )]
    pub snapshot_interval: Duration,
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            snapshot_interval: default_snapshot_interval(),
        }
    }
}

const fn default_snapshot_interval() -> Duration {
    Duration::from_secs(60)
}

fn deserialize_snapshot_interval<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let invalid = || {
        serde::de::Error::custom(
            "invalid field `snapshot_interval`: expected a nonnegative integer with an ms, s, m, \
             h, or d suffix, or \"0\" to disable snapshots",
        )
    };
    let value = String::deserialize(deserializer).map_err(|_| invalid())?;
    if value == "0" {
        return Ok(Duration::ZERO);
    }
    parse_duration(&value).ok_or_else(invalid)
}

/// Inline previews of tool output streams. Output within both limits is
/// shown whole; longer output shows its first and last lines (see
/// [`ToolOutputConfig::kept_lines`]), splitting `max_bytes` between them in
/// the same ratio.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolOutputConfig {
    #[serde(default = "default_output_lines")]
    pub max_lines: usize,
    #[serde(default = "default_output_bytes")]
    pub max_bytes: usize,
    #[serde(default)]
    pub head_lines: Option<usize>,
    #[serde(default)]
    pub tail_lines: Option<usize>,
}

/// Inline previews of a subagent's final report, truncated like tool output.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentOutputConfig {
    #[serde(default = "default_subagent_output_lines")]
    pub max_lines: usize,
    #[serde(default = "default_subagent_output_bytes")]
    pub max_bytes: usize,
    #[serde(default)]
    pub head_lines: Option<usize>,
    #[serde(default)]
    pub tail_lines: Option<usize>,
}

/// Lines a truncated preview keeps from its start and its end. An omitted
/// count is `default`, capped to the room `max_lines` leaves it: the rest
/// after the other count, or its half (the start's rounded up) when both are
/// omitted.
fn kept_lines(
    max_lines: usize,
    (head, tail): (Option<usize>, Option<usize>),
    default: usize,
) -> (usize, usize) {
    match (head, tail) {
        (Some(head), Some(tail)) => (head, tail),
        (Some(head), None) => (head, default.min(max_lines.saturating_sub(head))),
        (None, Some(tail)) => (default.min(max_lines.saturating_sub(tail)), tail),
        (None, None) => (
            default.min(max_lines - max_lines / 2),
            default.min(max_lines / 2),
        ),
    }
}

impl ToolOutputConfig {
    /// Lines kept from each end of a truncated stream when not configured.
    pub const DEFAULT_KEPT_LINES: usize = 100;

    /// Lines a truncated stream keeps from its start and its end.
    #[must_use]
    pub fn kept_lines(&self) -> (usize, usize) {
        kept_lines(
            self.max_lines,
            (self.head_lines, self.tail_lines),
            Self::DEFAULT_KEPT_LINES,
        )
    }
}

impl SubagentOutputConfig {
    /// Lines kept from each end of a truncated report when not configured.
    pub const DEFAULT_KEPT_LINES: usize = 20;

    /// Lines a truncated report keeps from its start and its end.
    #[must_use]
    pub fn kept_lines(&self) -> (usize, usize) {
        kept_lines(
            self.max_lines,
            (self.head_lines, self.tail_lines),
            Self::DEFAULT_KEPT_LINES,
        )
    }
}

/// The largest `subagent_output.max_bytes`: a stored subagent preview, with
/// its omission marker, must fit the 64 KiB event bound.
pub const SUBAGENT_OUTPUT_MAX_BYTES: usize = 60 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentMdConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
}
impl Default for AgentMdConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LoopWarningConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
}
impl Default for LoopWarningConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}
impl Default for ToolOutputConfig {
    fn default() -> Self {
        Self {
            max_lines: default_output_lines(),
            max_bytes: default_output_bytes(),
            head_lines: None,
            tail_lines: None,
        }
    }
}
impl Default for SubagentOutputConfig {
    fn default() -> Self {
        Self {
            max_lines: default_subagent_output_lines(),
            max_bytes: default_subagent_output_bytes(),
            head_lines: None,
            tail_lines: None,
        }
    }
}
const fn default_output_lines() -> usize {
    500
}
const fn default_output_bytes() -> usize {
    12_800
}
const fn default_subagent_output_lines() -> usize {
    100
}
const fn default_subagent_output_bytes() -> usize {
    10 * 1024
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalConfig {
    /// How long an escalated approval waits for the user, in milliseconds.
    /// Absent, or at most zero, it waits until it is answered.
    #[serde(default)]
    pub timeout_ms: Option<i64>,
    /// The approval reviewer's prompt-cache lifetime, mapped onto its
    /// model's provider (approval reviewer spec section 5).
    #[serde(default)]
    pub cache_ttl: ApprovalCacheTtl,
    /// The permission mode of a new session tree whose client names none.
    #[serde(default)]
    pub default_mode: DefaultPermissionMode,
    /// The most context the approval reviewer's conversation uses, in
    /// tokens: its model's window when that is smaller. A new epoch starts
    /// when the next review would not fit. At most zero: the model's window.
    #[serde(default = "default_reviewer_context_tokens")]
    pub max_context_tokens: i64,
    /// How many of its last reviews the approval reviewer keeps as sent
    /// when its conversation starts over, within half its window. At most
    /// zero: none, and the whole conversation is rendered afresh.
    #[serde(default = "default_kept_reviews")]
    pub kept_reviews: i64,
}

impl Default for ApprovalConfig {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            cache_ttl: ApprovalCacheTtl::default(),
            default_mode: DefaultPermissionMode::default(),
            max_context_tokens: default_reviewer_context_tokens(),
            kept_reviews: default_kept_reviews(),
        }
    }
}

const fn default_reviewer_context_tokens() -> i64 {
    32_000
}

const fn default_kept_reviews() -> i64 {
    5
}

impl ApprovalConfig {
    /// `max_context_tokens` as a cap, or `None` when at most zero.
    #[must_use]
    pub fn reviewer_context_cap(&self) -> Option<u64> {
        u64::try_from(self.max_context_tokens)
            .ok()
            .filter(|tokens| *tokens > 0)
    }

    /// `kept_reviews` as a count, zero when at most zero.
    #[must_use]
    pub fn kept_review_count(&self) -> usize {
        usize::try_from(self.kept_reviews).unwrap_or(0)
    }
}

/// `[approval] default_mode`: the permission mode a new session tree starts
/// in unless its client names one. Unlike the wire's open
/// [`PermissionMode`](cookie_agent_protocol::PermissionMode), an unknown
/// value is an error rather than `ask`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultPermissionMode {
    #[default]
    AutoApprove,
    AutoApproveN,
    AutoApproveY,
    Ask,
    Yolo,
}

impl DefaultPermissionMode {
    /// The mode as the protocol names it.
    #[must_use]
    pub const fn mode(self) -> cookie_agent_protocol::PermissionMode {
        use cookie_agent_protocol::PermissionMode;
        match self {
            Self::AutoApprove => PermissionMode::AutoApprove,
            Self::AutoApproveN => PermissionMode::AutoApproveN,
            Self::AutoApproveY => PermissionMode::AutoApproveY,
            Self::Ask => PermissionMode::Ask,
            Self::Yolo => PermissionMode::Yolo,
        }
    }
}

/// `[approval] cache_ttl`: how long the approval reviewer's conversation
/// stays in its provider's prompt cache. A TTL the provider does not offer
/// becomes the nearest one it does; `provider` is the reviewer model's
/// provider's own cache configuration, and `off` writes no cache.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum ApprovalCacheTtl {
    #[default]
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "30m")]
    ThirtyMinutes,
    #[serde(rename = "12h")]
    TwelveHours,
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "provider")]
    Provider,
    #[serde(rename = "off")]
    Off,
}

impl ApprovalCacheTtl {
    /// The lifetime in minutes, or `None` for `provider` and `off`.
    #[must_use]
    pub const fn minutes(self) -> Option<u32> {
        match self {
            Self::FiveMinutes => Some(5),
            Self::ThirtyMinutes => Some(30),
            Self::OneHour => Some(60),
            Self::TwelveHours => Some(720),
            Self::Provider | Self::Off => None,
        }
    }

    /// The value as written in `config.toml`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OneHour => "1h",
            Self::ThirtyMinutes => "30m",
            Self::TwelveHours => "12h",
            Self::FiveMinutes => "5m",
            Self::Provider => "provider",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationConfig {
    #[serde(default = "default_delegation_depth")]
    pub max_depth: u32,
    #[serde(default = "default_delegation_concurrency")]
    pub max_concurrency: Option<u32>,
    #[serde(default = "default_max_resident_subagents")]
    pub max_resident_subagents: usize,
    #[serde(
        default = "default_idle_eviction_after",
        deserialize_with = "deserialize_duration"
    )]
    pub idle_eviction_after: Duration,
}
impl Default for DelegationConfig {
    fn default() -> Self {
        Self {
            max_depth: default_delegation_depth(),
            max_concurrency: default_delegation_concurrency(),
            max_resident_subagents: default_max_resident_subagents(),
            idle_eviction_after: default_idle_eviction_after(),
        }
    }
}
const fn default_delegation_depth() -> u32 {
    3
}
const fn default_delegation_concurrency() -> Option<u32> {
    Some(4)
}
const fn default_max_resident_subagents() -> usize {
    20
}
const fn default_idle_eviction_after() -> Duration {
    Duration::from_secs(60 * 60)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagingConfig {
    #[serde(default = "default_messaging_enabled")]
    pub enabled: bool,
    /// Deepest accepted agent-mail chain depth. `0` (or any negative value)
    /// disables the guard; there is no load-time validation beyond the type.
    #[serde(default)]
    pub max_hops: i32,
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: usize,
    /// Pending agent mail one recipient may hold at once, from any sender.
    #[serde(default = "default_max_pending_per_session")]
    pub max_pending_per_session: usize,
    /// Unacknowledged mail one directed sender→recipient pair may hold at
    /// once. `0` disables the guard.
    #[serde(default = "default_max_inflight_per_pair")]
    pub max_inflight_per_pair: u32,
}
impl Default for MessagingConfig {
    fn default() -> Self {
        Self {
            enabled: default_messaging_enabled(),
            max_hops: 0,
            max_body_bytes: default_max_body_bytes(),
            max_pending_per_session: default_max_pending_per_session(),
            max_inflight_per_pair: default_max_inflight_per_pair(),
        }
    }
}
/// `[producers]`: bounds on what external producers (plugins and runtimes)
/// may send.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducersConfig {
    /// Largest body an external producer may send, in UTF-8 bytes.
    #[serde(default = "default_producer_max_body_bytes")]
    pub max_body_bytes: usize,
}
impl Default for ProducersConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: default_producer_max_body_bytes(),
        }
    }
}
const fn default_producer_max_body_bytes() -> usize {
    64 * 1024
}
/// The ceiling of `[producers] max_body_bytes`: the 4 MiB frame a plugin
/// message travels in.
pub const PRODUCER_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// The built-in tool groups the deferral policy defers on a model that loads
/// deferred tools (`docs/site/specs/stable-prefix.md` section 3).
pub const DEFERRED_BUILTIN_GROUPS: &[&str] = &[
    "agents", "assets", "cron", "forwards", "goal", "memory", "runtimes", "webhooks",
];

/// The error for an `always_load` entry that names no built-in group,
/// listing the groups [`DEFERRED_BUILTIN_GROUPS`] accepts.
static ALWAYS_LOAD_GROUPS_REASON: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let (last, rest) = DEFERRED_BUILTIN_GROUPS
        .split_last()
        .expect("built-in deferred groups");
    format!(
        "deferred_tools.always_load names only {}, and {last}",
        rest.join(", ")
    )
});

/// `[deferred_tools]`: which deferred tools are sent up front instead.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DeferredToolsConfig {
    /// Built-in groups of [`DEFERRED_BUILTIN_GROUPS`] sent up front.
    #[serde(default)]
    pub always_load: Vec<String>,
}
impl DeferredToolsConfig {
    /// Whether the tools of built-in group `group` are sent up front.
    #[must_use]
    pub fn always_loads(&self, group: &str) -> bool {
        self.always_load.iter().any(|name| name == group)
    }

    fn invalid_reason(&self) -> Option<&'static str> {
        if self
            .always_load
            .iter()
            .any(|name| !DEFERRED_BUILTIN_GROUPS.contains(&name.as_str()))
        {
            return Some(ALWAYS_LOAD_GROUPS_REASON.as_str());
        }
        let mut seen = std::collections::BTreeSet::new();
        if !self.always_load.iter().all(|name| seen.insert(name)) {
            return Some("deferred_tools.always_load names a group twice");
        }
        None
    }
}

/// `[cron]`: the daemon's cron jobs (`docs/site/specs/cron.md` section 10).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CronConfig {
    /// Whether the daemon fires jobs; `false` keeps the jobs, the requests,
    /// and the tools working and records each due fire as skipped.
    #[serde(default = "default_cron_enabled")]
    pub enabled: bool,
    /// Failures in a row that disable a job, unless the job sets its own.
    #[serde(default = "default_cron_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
    /// Fires each job's history keeps, oldest dropped first.
    #[serde(default = "default_cron_history")]
    pub history: usize,
    /// How late a fire missed while the daemon was down still runs: at
    /// start, a job's latest missed fire within this of the start fires
    /// once. Zero catches nothing up.
    #[serde(
        default = "default_cron_missed_grace",
        deserialize_with = "deserialize_duration"
    )]
    pub missed_grace: Duration,
}
impl Default for CronConfig {
    fn default() -> Self {
        Self {
            enabled: default_cron_enabled(),
            max_consecutive_failures: default_cron_max_consecutive_failures(),
            history: default_cron_history(),
            missed_grace: default_cron_missed_grace(),
        }
    }
}
impl CronConfig {
    /// The most fires a job's history may keep.
    pub const MAX_HISTORY: usize = 1000;

    fn invalid_reason(&self) -> Option<&'static str> {
        if self.max_consecutive_failures == 0 {
            return Some("cron.max_consecutive_failures must be positive");
        }
        if self.history == 0 || self.history > Self::MAX_HISTORY {
            return Some("cron.history must be 1..1000");
        }
        None
    }
}
/// `[notifications]`: Web Push notifications to the user's browsers
/// (`docs/site/specs/push-notifications.md` section 10).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NotificationsConfig {
    /// Whether the daemon sends pushes; `false` keeps the subscriptions
    /// and the requests working.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// What a notification says of the session.
    #[serde(default)]
    pub preview: NotificationPreview,
    /// Notify for approvals and agent questions waiting for the user.
    #[serde(default = "yes")]
    pub approvals: bool,
    /// Notify when a root session a new-session cron job created settles.
    #[serde(default = "yes")]
    pub cron_sessions: bool,
    /// The VAPID `sub` claim, an `https:` or `mailto:` URL; absent, the
    /// repository URL the daemon was built from.
    #[serde(default)]
    pub contact: Option<String>,
}
impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preview: NotificationPreview::default(),
            approvals: true,
            cron_sessions: true,
            contact: None,
        }
    }
}
impl NotificationsConfig {
    fn invalid_reason(&self) -> Option<&'static str> {
        let contact = self.contact.as_deref()?;
        let valid = contact
            .strip_prefix("https://")
            .is_some_and(|rest| !rest.is_empty() && !rest.contains(char::is_whitespace))
            || contact
                .strip_prefix("mailto:")
                .is_some_and(|rest| rest.contains('@') && !rest.contains(char::is_whitespace));
        (!valid).then_some("notifications.contact must be an https: or mailto: URL")
    }
}

/// `[shell_environment]`: how runtimes capture the user's shell environment
/// for the processes they start (`docs/site/specs/shell-environment.md`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShellEnvironmentConfig {
    #[serde(
        default = "default_shell_capture",
        deserialize_with = "strict_shell_capture"
    )]
    pub capture: ShellCapture,
    /// How long a capture may take; 0 or less waits indefinitely.
    #[serde(default = "default_shell_capture_timeout_ms")]
    pub timeout_ms: i64,
    /// The shell to capture with; the runtime's `$SHELL` when empty.
    #[serde(default)]
    pub shell: String,
}

impl Default for ShellEnvironmentConfig {
    fn default() -> Self {
        Self {
            capture: default_shell_capture(),
            timeout_ms: default_shell_capture_timeout_ms(),
            shell: String::new(),
        }
    }
}

impl ShellEnvironmentConfig {
    /// These settings with the keys `runtime` sets replaced.
    #[must_use]
    pub fn overridden(&self, runtime: &ShellEnvironmentOverride) -> Self {
        Self {
            capture: runtime.capture.unwrap_or(self.capture),
            timeout_ms: runtime.timeout_ms.unwrap_or(self.timeout_ms),
            shell: runtime.shell.clone().unwrap_or_else(|| self.shell.clone()),
        }
    }

    /// The settings as the runtime protocol carries them.
    #[must_use]
    pub fn settings(&self) -> ShellEnvironmentSettings {
        ShellEnvironmentSettings {
            capture: self.capture,
            timeout_ms: self.timeout_ms,
            shell: self.shell.clone(),
        }
    }
}

const fn default_shell_capture() -> ShellCapture {
    ShellCapture::Interactive
}

/// `capture` as configuration takes it: only the values this build knows.
/// The protocol's `ShellCapture` is open and reads an unknown value as
/// `off`, which configuration must refuse instead.
fn strict_shell_capture<'de, D>(deserializer: D) -> Result<ShellCapture, D::Error>
where
    D: serde::Deserializer<'de>,
{
    const VALUES: &[&str] = &["interactive", "login", "off"];
    match String::deserialize(deserializer)?.as_str() {
        "interactive" => Ok(ShellCapture::Interactive),
        "login" => Ok(ShellCapture::Login),
        "off" => Ok(ShellCapture::Off),
        other => Err(serde::de::Error::unknown_variant(other, VALUES)),
    }
}

fn strict_optional_shell_capture<'de, D>(deserializer: D) -> Result<Option<ShellCapture>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    strict_shell_capture(deserializer).map(Some)
}

const fn default_shell_capture_timeout_ms() -> i64 {
    10_000
}

/// `[runtimes.<id>.shell_environment]`: the `[shell_environment]` keys one
/// runtime replaces; an absent key keeps the top-level table's.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShellEnvironmentOverride {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "strict_optional_shell_capture"
    )]
    pub capture: Option<ShellCapture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
}

/// `[processes]`: how runtimes start the processes agents run
/// (`docs/site/specs/job-scopes.md`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProcessesConfig {
    /// Whether each `bash` call, ACP agent, and stdio MCP server starts in
    /// a transient systemd scope of its own.
    #[serde(default, deserialize_with = "strict_systemd_scopes")]
    pub systemd_scopes: SystemdScopes,
    /// `MemoryHigh=` for `cookie-jobs.slice`, which holds every scope: a
    /// size (`100G`), a share of RAM (`80%`), or `infinity`; absent for no
    /// limit.
    #[serde(default)]
    pub jobs_memory_high: Option<String>,
}

impl ProcessesConfig {
    /// These settings with the keys `runtime` sets replaced.
    #[must_use]
    pub fn overridden(&self, runtime: &ProcessesOverride) -> Self {
        Self {
            systemd_scopes: runtime.systemd_scopes.unwrap_or(self.systemd_scopes),
            jobs_memory_high: runtime
                .jobs_memory_high
                .clone()
                .or_else(|| self.jobs_memory_high.clone()),
        }
    }

    /// The settings as the runtime protocol carries them.
    #[must_use]
    pub fn settings(&self) -> ProcessSettings {
        ProcessSettings {
            systemd_scopes: self.systemd_scopes,
            jobs_memory_high: self
                .jobs_memory_high
                .clone()
                .filter(|value| value != "infinity")
                .unwrap_or_default(),
        }
    }

    fn invalid_reason(&self) -> Option<&'static str> {
        self.jobs_memory_high
            .as_deref()
            .and_then(invalid_memory_high)
    }
}

/// Why `value` is not a `jobs_memory_high` systemd takes, if it is not.
pub(crate) fn invalid_memory_high(value: &str) -> Option<&'static str> {
    const REASON: &str = "processes.jobs_memory_high must be a size such as `100G` \
                          (a whole number of bytes, or one followed by K, M, G, or T), a share \
                          of RAM such as `80%`, or `infinity`";
    if value == "infinity" {
        return None;
    }
    if let Some(percent) = value.strip_suffix('%') {
        let valid = percent
            .parse::<f64>()
            .is_ok_and(|share| share > 0.0 && share <= 100.0)
            && percent.chars().all(|c| c.is_ascii_digit() || c == '.');
        return (!valid).then_some(REASON);
    }
    let digits = value.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(value);
    let valid = !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && digits.parse::<u64>().is_ok_and(|size| size > 0);
    (!valid).then_some(REASON)
}

/// `systemd_scopes` as configuration takes it: only the values this build
/// knows. The protocol's `SystemdScopes` is open and reads an unknown value
/// as `off`, which configuration must refuse instead.
fn strict_systemd_scopes<'de, D>(deserializer: D) -> Result<SystemdScopes, D::Error>
where
    D: serde::Deserializer<'de>,
{
    const VALUES: &[&str] = &["auto", "off"];
    match String::deserialize(deserializer)?.as_str() {
        "auto" => Ok(SystemdScopes::Auto),
        "off" => Ok(SystemdScopes::Off),
        other => Err(serde::de::Error::unknown_variant(other, VALUES)),
    }
}

fn strict_optional_systemd_scopes<'de, D>(
    deserializer: D,
) -> Result<Option<SystemdScopes>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    strict_systemd_scopes(deserializer).map(Some)
}

/// `[runtimes.<id>.processes]`: the `[processes]` keys one runtime
/// replaces; an absent key keeps the top-level table's.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessesOverride {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "strict_optional_systemd_scopes"
    )]
    pub systemd_scopes: Option<SystemdScopes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs_memory_high: Option<String>,
}

/// `[notifications] preview`: how much of the session a notification
/// shows on the lock screen.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum NotificationPreview {
    /// The start of the final reply, the error, the tool call, or the
    /// question.
    #[default]
    Reply,
    /// Only what happened: finished, failed, or waiting.
    Status,
}

/// `[skills]`: whether the daemon keeps the official skills up to date and
/// offers them (`docs/site/specs/default-models-and-onboarding.md` section
/// 13).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SkillsConfig {
    /// Refresh the official skills at start and daily, and offer them below
    /// the user's own; `false` stops refreshing and leaves them unused.
    #[serde(default = "yes")]
    pub official: bool,
}
impl Default for SkillsConfig {
    fn default() -> Self {
        Self { official: true }
    }
}

/// The agent a new root session starts with when `[agents] default` is
/// unset: the official assistant.
pub const DEFAULT_ROOT_AGENT_ID: &str = "primary";

/// `[agents]`: whether the daemon keeps the official agents up to date and
/// offers them, and which agent new sessions start with
/// (`docs/site/specs/machines-on-demand.md` section 2.1).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentsConfig {
    /// Refresh the official agents at start and daily, and offer them below
    /// the user's own documents; `false` stops refreshing and leaves them
    /// unused.
    #[serde(default = "yes")]
    pub official: bool,
    /// The agent a new root session starts with when neither its client nor
    /// its project chooses one, and the agent a later turn falls back to
    /// when its own is gone. `None` means [`DEFAULT_ROOT_AGENT_ID`].
    #[serde(default)]
    pub default: Option<cookie_agent_identity::AgentId>,
}
impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            official: true,
            default: None,
        }
    }
}
impl AgentsConfig {
    /// The default agent's ID: `default`, else [`DEFAULT_ROOT_AGENT_ID`].
    #[must_use]
    pub fn default_agent(&self) -> cookie_agent_identity::AgentId {
        self.default.clone().unwrap_or_else(|| {
            cookie_agent_identity::AgentId::new(DEFAULT_ROOT_AGENT_ID).expect("a valid agent ID")
        })
    }
}

/// `[transfer]`: the `transfer` tool's limit
/// (`docs/site/specs/machines-on-demand.md` section 6.3).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TransferConfig {
    /// The most bytes one transfer moves: a file's size, or a folder's
    /// tar archive including headers and padding. 0 or less means no limit.
    #[serde(default)]
    pub max_bytes: i64,
}

impl TransferConfig {
    /// The limit in bytes, `None` when there is none.
    #[must_use]
    pub fn limit(&self) -> Option<u64> {
        u64::try_from(self.max_bytes)
            .ok()
            .filter(|bytes| *bytes > 0)
    }
}

/// `[restart_recovery]`: what happens to the sessions a daemon restart cut
/// off (`docs/site/specs/restart-recovery.md` section 7).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RestartRecoveryConfig {
    /// Resume the sessions a restart cut off as soon as the daemon is up,
    /// rather than waiting for Resume or the user's next message.
    #[serde(default)]
    pub auto_resume: bool,
    /// How far back the startup scan looks for them, by their last
    /// activity.
    #[serde(default)]
    pub scan_window: ScanWindow,
}

/// `[sessions]`: how the daemon keeps sessions
/// (`docs/site/specs/large-sessions.md` section 3).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SessionsConfig {
    /// `[sessions.archive]`: archiving sessions automatically.
    #[serde(default)]
    pub archive: SessionArchiveConfig,
}

/// `[sessions.archive]`: when finished sessions are archived on their own
/// (`docs/site/specs/large-sessions.md` section 3.3). A value of 0 or less
/// is no limit.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SessionArchiveConfig {
    /// `false` turns automatic archiving off; the Archive action still works.
    #[serde(default = "default_true")]
    pub auto: bool,
    /// Hours a root's tree is idle before it is archived.
    #[serde(default = "default_root_idle_hours")]
    pub root_idle_hours: i64,
    /// Hours a superseded subagent's subtree is idle before it is archived.
    #[serde(default = "default_subagent_idle_hours")]
    pub subagent_idle_hours: i64,
    /// How many newer subagents of the same parent supersede one.
    #[serde(default = "default_subagents_newer_sessions")]
    pub subagents_newer_sessions: i64,
}

const fn default_true() -> bool {
    true
}

const fn default_root_idle_hours() -> i64 {
    168
}

const fn default_subagent_idle_hours() -> i64 {
    24
}

const fn default_subagents_newer_sessions() -> i64 {
    10
}

impl Default for SessionArchiveConfig {
    fn default() -> Self {
        Self {
            auto: default_true(),
            root_idle_hours: default_root_idle_hours(),
            subagent_idle_hours: default_subagent_idle_hours(),
            subagents_newer_sessions: default_subagents_newer_sessions(),
        }
    }
}

impl SessionArchiveConfig {
    /// How long a root's tree must be idle; zero for no limit.
    #[must_use]
    pub fn root_idle(&self) -> Duration {
        hours(self.root_idle_hours)
    }

    /// How long a subagent's subtree must be idle; zero for no limit.
    #[must_use]
    pub fn subagent_idle(&self) -> Duration {
        hours(self.subagent_idle_hours)
    }

    /// How many newer siblings supersede a subagent; `None` when being
    /// superseded is not required.
    #[must_use]
    pub fn newer_subagents(&self) -> Option<u64> {
        u64::try_from(self.subagents_newer_sessions)
            .ok()
            .filter(|count| *count > 0)
    }
}

fn hours(value: i64) -> Duration {
    u64::try_from(value).ok().map_or(Duration::ZERO, |hours| {
        Duration::from_secs(hours.saturating_mul(3_600))
    })
}

/// `[restart_recovery] scan_window`: a duration such as `"1d"`; `"0"` (or
/// any zero duration) turns the startup scan off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanWindow(Option<Duration>);

impl ScanWindow {
    /// A window of `duration`; zero turns the scan off.
    #[must_use]
    pub fn new(duration: Duration) -> Self {
        Self((!duration.is_zero()).then_some(duration))
    }

    /// How far back the scan looks, `None` when it is off.
    #[must_use]
    pub const fn window(self) -> Option<Duration> {
        self.0
    }
}

impl Default for ScanWindow {
    fn default() -> Self {
        Self::new(Duration::from_secs(24 * 60 * 60))
    }
}

impl<'de> Deserialize<'de> for ScanWindow {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        let text = text.trim();
        if text == "0" {
            return Ok(Self(None));
        }
        parse_duration(text).map(Self::new).ok_or_else(|| {
            serde::de::Error::custom(
                "scan_window must be an integer followed by ms, s, m, h, or d, or \"0\" to turn \
                 the scan off",
            )
        })
    }
}

/// `[speech]`: voice input's transcription backends
/// (`docs/site/specs/voice-input.md` section 5).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechConfig {
    /// The backends, tried in order: 1 to [`SpeechConfig::MAX_BACKENDS`].
    pub backends: Vec<SpeechBackend>,
    /// A language hint (ISO 639-1); `None` lets the backend detect it.
    #[serde(default)]
    pub language: Option<String>,
    /// Names and terms the backend should spell as written.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The longest recording the web client makes, in seconds; 0 or less
    /// means no limit.
    #[serde(default = "default_speech_max_seconds")]
    pub max_seconds: i64,
    /// The largest recording the daemon accepts, in bytes; 0 or less means
    /// no limit.
    #[serde(default = "default_speech_max_bytes")]
    pub max_bytes: i64,
    /// How clients record: the browser's compressed format, or WAV, which
    /// every backend reads.
    #[serde(default)]
    pub recording: SpeechRecording,
}

/// `[speech] recording`: how clients record.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SpeechRecording {
    /// Uncompressed 16 kHz mono WAV, for services that cannot read WebM.
    Wav,
    /// WebM or Ogg with Opus, else MP4 audio, as the browser records.
    #[default]
    Compressed,
}

/// One transcription backend of `[speech]`: a configured provider, or an
/// OpenAI-compatible endpoint with its own auth.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechBackend {
    /// What errors and the log call it; `None`: the provider, else the
    /// endpoint's host.
    #[serde(default)]
    pub name: Option<String>,
    /// A configured provider whose URL and credentials the backend uses.
    #[serde(default)]
    pub provider: Option<ProviderId>,
    /// An OpenAI-compatible base URL, `<endpoint>/audio/transcriptions`.
    #[serde(default)]
    pub endpoint: Option<EndpointUrl>,
    /// With `endpoint`: its auth; `None` is `no-auth-v1`.
    #[serde(default)]
    pub auth: Option<AuthDefinition>,
    /// The model the request names.
    pub model: String,
    /// Request headers, after the global ones.
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: BTreeMap<HeaderName, SafeStaticHeaderValue>,
    /// How long one request may take, in seconds; 0 or less means no
    /// limit.
    #[serde(default)]
    pub timeout_secs: i64,
}

fn default_speech_max_seconds() -> i64 {
    300
}

fn default_speech_max_bytes() -> i64 {
    24 * 1024 * 1024
}

/// The auth methods an `endpoint` backend may use.
pub const SPEECH_AUTH_METHODS: &[&str] = &["no-auth-v1", "bearer-api-key-v1", "api-key-header-v1"];

impl SpeechConfig {
    pub const MAX_BACKENDS: usize = 8;
    pub const MAX_PROMPT_CHARS: usize = 1_000;
    pub const MAX_NAME_CHARS: usize = 64;
    pub const MAX_MODEL_BYTES: usize = 256;

    /// The recording limit in seconds, `None` when there is none.
    #[must_use]
    pub fn seconds_limit(&self) -> Option<u64> {
        u64::try_from(self.max_seconds)
            .ok()
            .filter(|value| *value > 0)
    }

    /// The size limit in bytes, `None` when there is none.
    #[must_use]
    pub fn bytes_limit(&self) -> Option<u64> {
        u64::try_from(self.max_bytes)
            .ok()
            .filter(|value| *value > 0)
    }

    #[must_use]
    pub fn invalid_reason(&self) -> Option<&'static str> {
        if self.backends.is_empty() || self.backends.len() > Self::MAX_BACKENDS {
            return Some("`[speech] backends` holds 1 to 8 backends");
        }
        if let Some(language) = &self.language
            && (language.is_empty()
                || language.len() > 16
                || !language
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
        {
            return Some("`[speech] language` is a language code such as `en`");
        }
        if let Some(prompt) = &self.prompt
            && (prompt.trim().is_empty() || prompt.chars().count() > Self::MAX_PROMPT_CHARS)
        {
            return Some("`[speech] prompt` is 1 to 1000 characters");
        }
        self.backends.iter().find_map(SpeechBackend::invalid_reason)
    }
}

impl SpeechBackend {
    /// What errors and the log call the backend.
    #[must_use]
    pub fn label(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        if let Some(provider) = &self.provider {
            return provider.to_string();
        }
        self.endpoint
            .as_ref()
            .and_then(|endpoint| url::Url::parse(endpoint.as_str()).ok())
            .and_then(|url| {
                let host = url.host_str()?.to_owned();
                Some(
                    url.port()
                        .map_or(host.clone(), |port| format!("{host}:{port}")),
                )
            })
            .unwrap_or_else(|| "speech backend".to_owned())
    }

    /// How long one request may take, `None` when there is no limit.
    #[must_use]
    pub fn timeout(&self) -> Option<Duration> {
        u64::try_from(self.timeout_secs)
            .ok()
            .filter(|value| *value > 0)
            .map(Duration::from_secs)
    }

    fn invalid_reason(&self) -> Option<&'static str> {
        match (&self.provider, &self.endpoint) {
            (Some(_), Some(_)) | (None, None) => {
                return Some("a `[speech]` backend names a `provider` or an `endpoint`, not both");
            }
            (Some(_), None) if self.auth.is_some() => {
                return Some(
                    "a `[speech]` backend with a `provider` uses its credentials; remove `auth`",
                );
            }
            _ => {}
        }
        if self.model.trim().is_empty() || self.model.len() > SpeechConfig::MAX_MODEL_BYTES {
            return Some("a `[speech]` backend's `model` is 1 to 256 bytes");
        }
        if let Some(name) = &self.name
            && (name.trim().is_empty() || name.chars().count() > SpeechConfig::MAX_NAME_CHARS)
        {
            return Some("a `[speech]` backend's `name` is 1 to 64 characters");
        }
        if let Some(auth) = &self.auth
            && cookie_agent_models::recipes::validate_auth_definition(auth, SPEECH_AUTH_METHODS)
                .is_err()
        {
            return Some(
                "a `[speech]` backend's `auth` is `no-auth-v1`, `bearer-api-key-v1` with `api_key`, or `api-key-header-v1` with `api_key` and a `header_name`",
            );
        }
        if validate_header_ownership(&self.headers, "speech backend").is_err() {
            return Some("a `[speech]` backend's `headers` cannot set a header the request owns");
        }
        None
    }
}

/// `[public]`: the daemon's public address and its public-only listener
/// (`docs/site/specs/share-links.md` section 6, renamed from `[share]` by
/// `docs/site/specs/webhooks.md` decision 5).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PublicConfig {
    /// The public address share links and webhook URLs are built on, such
    /// as `https://hooks.example.com`: an `http://` or `https://` URL with
    /// no credentials, query, or fragment. Unset, `[server] page_url`.
    #[serde(default)]
    pub url: Option<String>,
    /// A second listener that serves only the public paths (share links
    /// and webhooks), such as `127.0.0.1:7420`, for a tunnel to point at.
    #[serde(default)]
    pub listen: Option<std::net::SocketAddr>,
}

impl PublicConfig {
    fn invalid_reason(&self) -> Option<&'static str> {
        if self.url.as_deref().is_some_and(|url| !valid_page_url(url)) {
            return Some("public.url must be an http:// or https:// URL with no query or fragment");
        }
        if self.listen.is_some_and(|address| address.port() == 0) {
            return Some("public.listen must name a port other than 0");
        }
        None
    }
}

/// `[share]`: public share links to assets
/// (`docs/site/specs/share-links.md` section 6).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShareConfig {
    /// Whether the daemon serves share links and makes new ones. Off,
    /// every link answers as gone, and links are kept.
    #[serde(default = "yes")]
    pub enabled: bool,
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// `[webhooks]`: incoming webhooks (`docs/site/specs/webhooks.md`
/// section 11).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WebhooksConfig {
    /// Whether the daemon accepts requests; off, every webhook URL answers
    /// `404` and the webhooks are kept.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The largest request body accepted, in bytes; a larger one answers
    /// `413`.
    #[serde(default = "default_webhooks_max_body_bytes")]
    pub max_body_bytes: u64,
    /// The most of a body shown inline in the event's message, in bytes;
    /// a larger body is stored as an artifact and only its start shown.
    #[serde(default = "default_webhooks_inline_body_bytes")]
    pub inline_body_bytes: u64,
    /// Events a webhook accepts per rolling hour unless it sets its own;
    /// 0 or less means no limit.
    #[serde(default = "default_webhooks_max_per_hour")]
    pub max_per_hour: i64,
    /// Failures in a row that disable a webhook unless it sets its own;
    /// 0 or less never disables.
    #[serde(default = "default_webhooks_max_consecutive_failures")]
    pub max_consecutive_failures: i64,
    /// Events a new-session webhook's backlog holds while its sessions are
    /// all busy; a full backlog answers `503`.
    #[serde(default = "default_webhooks_backlog")]
    pub backlog: usize,
    /// Events each webhook's history keeps, oldest dropped first.
    #[serde(default = "default_webhooks_history")]
    pub history: usize,
}

impl Default for WebhooksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_body_bytes: default_webhooks_max_body_bytes(),
            inline_body_bytes: default_webhooks_inline_body_bytes(),
            max_per_hour: default_webhooks_max_per_hour(),
            max_consecutive_failures: default_webhooks_max_consecutive_failures(),
            backlog: default_webhooks_backlog(),
            history: default_webhooks_history(),
        }
    }
}

impl WebhooksConfig {
    /// The largest `max_body_bytes`: 64 MiB.
    pub const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;
    /// The largest `inline_body_bytes`: 1 MiB, so an event's message stays
    /// within the producer body limit.
    pub const MAX_INLINE_BODY_BYTES: u64 = 1024 * 1024;
    /// The largest `backlog`.
    pub const MAX_BACKLOG: usize = 10_000;
    /// The largest `history`.
    pub const MAX_HISTORY: usize = 1000;

    /// The rate limit per hour, `None` when there is none.
    #[must_use]
    pub fn per_hour_limit(&self) -> Option<u64> {
        u64::try_from(self.max_per_hour)
            .ok()
            .filter(|limit| *limit > 0)
    }

    /// The failures in a row that disable a webhook, `None` when none do.
    #[must_use]
    pub fn failure_limit(&self) -> Option<u64> {
        u64::try_from(self.max_consecutive_failures)
            .ok()
            .filter(|limit| *limit > 0)
    }

    fn invalid_reason(&self) -> Option<&'static str> {
        if self.max_body_bytes == 0 || self.max_body_bytes > Self::MAX_BODY_BYTES {
            return Some("webhooks.max_body_bytes must be 1..67108864");
        }
        if self.inline_body_bytes == 0 || self.inline_body_bytes > Self::MAX_INLINE_BODY_BYTES {
            return Some("webhooks.inline_body_bytes must be 1..1048576");
        }
        if self.backlog == 0 || self.backlog > Self::MAX_BACKLOG {
            return Some("webhooks.backlog must be 1..10000");
        }
        if self.history == 0 || self.history > Self::MAX_HISTORY {
            return Some("webhooks.history must be 1..1000");
        }
        None
    }
}

const fn default_webhooks_max_body_bytes() -> u64 {
    1024 * 1024
}

const fn default_webhooks_inline_body_bytes() -> u64 {
    16 * 1024
}

const fn default_webhooks_max_per_hour() -> i64 {
    60
}

const fn default_webhooks_max_consecutive_failures() -> i64 {
    3
}

const fn default_webhooks_backlog() -> usize {
    100
}

const fn default_webhooks_history() -> usize {
    50
}

/// What cookie does before sending a prompt into a running ACP turn.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum AcpSteeringMode {
    /// Let the adapter choose when to take the prompt.
    Adapter,
    /// Wait on cookie's side for reported foreground calls and MCP replies.
    AfterTools,
}

/// `[acp]`: how the daemon runs ACP agents
/// (`docs/site/specs/acp-agents.md` section 7).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AcpConfig {
    /// How long an agent's process stays up with no live session before it
    /// is stopped.
    #[serde(default = "default_acp_idle_shutdown_ms")]
    pub idle_shutdown_ms: u64,
    /// `[acp.steering]`: override the daemon's steering mode by the adapter
    /// name reported in its initialize response, not by its agent ID.
    #[serde(default)]
    pub steering: BTreeMap<String, AcpSteeringMode>,
    /// `[acp.agents.<agent>]`: the ACP agents every runtime offers (all but
    /// `global`), each run on the runtime's machine. A runtime's own
    /// `[runtimes.<id>.acp.agents.<agent>]` of the same key replaces it
    /// there.
    #[serde(skip)]
    pub agents: BTreeMap<cookie_agent_identity::AgentId, crate::AcpAgentConfig>,
    /// `[acp.agents]` as authored, checked into [`Self::agents`] once the
    /// configuration's layers are applied.
    #[serde(default, rename = "agents")]
    pub(crate) authored_agents: BTreeMap<String, crate::runtime_templates::RawAcpAgent>,
}
impl Default for AcpConfig {
    fn default() -> Self {
        Self {
            idle_shutdown_ms: default_acp_idle_shutdown_ms(),
            steering: BTreeMap::new(),
            agents: BTreeMap::new(),
            authored_agents: BTreeMap::new(),
        }
    }
}
impl AcpConfig {
    /// [`Self::idle_shutdown_ms`] as a duration.
    #[must_use]
    pub const fn idle_shutdown(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.idle_shutdown_ms)
    }

    fn invalid_reason(&self) -> Option<&'static str> {
        if self.idle_shutdown_ms == 0 {
            return Some("acp.idle_shutdown_ms must be positive");
        }
        self.steering
            .keys()
            .any(|name| name.is_empty() || name.trim() != name || name.chars().any(char::is_control))
            .then_some("acp.steering keys must be nonempty adapter names without surrounding whitespace or control characters")
    }
}
const fn default_acp_idle_shutdown_ms() -> u64 {
    5 * 60 * 1000
}
const fn default_cron_enabled() -> bool {
    true
}
const fn default_cron_missed_grace() -> Duration {
    Duration::from_secs(10 * 60)
}
const fn default_cron_max_consecutive_failures() -> u32 {
    3
}
const fn default_cron_history() -> usize {
    20
}

/// `[memory]`: size limits of memory documents and of the memory snapshot
/// (`docs/site/specs/memory.md` sections 11 and 16.9.7).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MemoryConfig {
    /// Whether runs have memory at all: off, no run gets the memory tools,
    /// a snapshot, or the memory section of the system prompt, and the notes
    /// stay on disk for the user to read and edit.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Largest `user://` category, frontmatter included, in bytes.
    #[serde(default = "default_memory_document_bytes")]
    pub user_max_bytes: usize,
    /// Largest `agent://` file, frontmatter included, in bytes.
    #[serde(default = "default_memory_document_bytes")]
    pub agent_max_bytes: usize,
    /// Largest `machine://` memory, frontmatter included, in bytes.
    #[serde(default = "default_memory_document_bytes")]
    pub machine_max_bytes: usize,
    /// Largest `project://` memory other than an overview, frontmatter
    /// included, in bytes.
    #[serde(default = "default_memory_document_bytes")]
    pub project_max_bytes: usize,
    /// Largest project overview (`project://<project>/overview`),
    /// frontmatter included, in bytes.
    #[serde(default = "default_memory_document_bytes")]
    pub overview_max_bytes: usize,
    /// Room for the user categories in a snapshot, in bytes of rendered
    /// text.
    #[serde(default = "default_memory_snapshot_user_bytes")]
    pub snapshot_user_bytes: usize,
    /// Room for the machine memory index in a snapshot, in bytes of
    /// rendered text, summed over all machines.
    #[serde(default = "default_memory_snapshot_index_bytes")]
    pub snapshot_index_bytes: usize,
}
impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            user_max_bytes: default_memory_document_bytes(),
            agent_max_bytes: default_memory_document_bytes(),
            machine_max_bytes: default_memory_document_bytes(),
            project_max_bytes: default_memory_document_bytes(),
            overview_max_bytes: default_memory_document_bytes(),
            snapshot_user_bytes: default_memory_snapshot_user_bytes(),
            snapshot_index_bytes: default_memory_snapshot_index_bytes(),
        }
    }
}
impl MemoryConfig {
    /// The bound a whole memory snapshot event stays under.
    pub const EVENT_MAX_BYTES: usize = 64 * 1024;
    /// What a snapshot's fixed text, headings, element tags, and escaping
    /// may add to the snapshot's limits. The limits are validated so that
    /// `agent_max_bytes + snapshot_user_bytes + snapshot_index_bytes +
    /// RENDER_OVERHEAD_BYTES <= EVENT_MAX_BYTES`.
    pub const RENDER_OVERHEAD_BYTES: usize = 8 * 1024;
    /// The largest sum of the snapshot's limits, and the largest any one
    /// document limit may be.
    pub const MAX_LIMITS_SUM: usize = Self::EVENT_MAX_BYTES - Self::RENDER_OVERHEAD_BYTES;

    fn invalid_reason(&self) -> Option<&'static str> {
        let documents = [
            self.user_max_bytes,
            self.agent_max_bytes,
            self.machine_max_bytes,
            self.project_max_bytes,
            self.overview_max_bytes,
        ];
        if documents
            .iter()
            .chain([&self.snapshot_user_bytes, &self.snapshot_index_bytes])
            .any(|limit| *limit == 0)
        {
            return Some("every memory limit must be positive");
        }
        if documents.iter().any(|limit| *limit > Self::MAX_LIMITS_SUM) {
            return Some("a memory document limit must not exceed 57344");
        }
        let sum = self
            .agent_max_bytes
            .checked_add(self.snapshot_user_bytes)
            .and_then(|sum| sum.checked_add(self.snapshot_index_bytes));
        if sum.is_none_or(|sum| sum > Self::MAX_LIMITS_SUM) {
            return Some(
                "memory.agent_max_bytes plus snapshot_user_bytes plus snapshot_index_bytes must not exceed 57344",
            );
        }
        None
    }
}
const fn default_memory_document_bytes() -> usize {
    16 * 1024
}
const fn default_memory_snapshot_user_bytes() -> usize {
    12 * 1024
}
const fn default_memory_snapshot_index_bytes() -> usize {
    4096
}

const fn default_messaging_enabled() -> bool {
    true
}
const fn default_max_body_bytes() -> usize {
    32_768
}
const fn default_max_pending_per_session() -> usize {
    32
}
const fn default_max_inflight_per_pair() -> u32 {
    4
}

fn deserialize_duration<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    parse_duration(&value).ok_or_else(|| {
        serde::de::Error::custom("duration must be an integer followed by ms, s, m, h, or d")
    })
}

fn parse_duration(value: &str) -> Option<Duration> {
    let unit_start = value.find(|character: char| !character.is_ascii_digit())?;
    let amount = value[..unit_start].parse::<u64>().ok()?;
    let unit = &value[unit_start..];
    let milliseconds = match unit {
        "ms" => amount,
        "s" => amount.checked_mul(1_000)?,
        "m" => amount.checked_mul(60_000)?,
        "h" => amount.checked_mul(3_600_000)?,
        "d" => amount.checked_mul(86_400_000)?,
        _ => return None,
    };
    Some(Duration::from_millis(milliseconds))
}
impl ApprovalConfig {
    /// The user's window to answer an escalated approval: `None` when it
    /// never ends (`timeout_ms` absent, or at most zero).
    #[must_use]
    pub fn window(&self) -> Option<Duration> {
        self.timeout_ms
            .and_then(|milliseconds| u64::try_from(milliseconds).ok())
            .filter(|milliseconds| *milliseconds > 0)
            .map(Duration::from_millis)
    }
}

#[derive(Clone, Debug)]
pub struct ContextCompactionConfig {
    pub auto_compaction: bool,
    pub trigger: ContextCompactionTrigger,
    pub max_summary_bytes: usize,
    /// Recent-history tail token budget; zero disables retention. Runtime caps it to available space.
    pub keep_recent_tokens: u64,
    /// Compaction shortly before a session's prompt cache expires
    /// (`docs/site/specs/cache-aware-idle.md` section 5).
    pub cache_expiry: CacheExpiryConfig,
}

/// `[context_compaction.cache_expiry]`: when to compact an idle session
/// shortly before its prompt cache expires.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CacheExpiryConfig {
    #[serde(default)]
    pub mode: CacheExpiryMode,
    /// How long before expiry the compaction starts, at most a fifth of
    /// the TTL.
    #[serde(
        default = "default_cache_slack",
        deserialize_with = "deserialize_duration"
    )]
    pub slack: Duration,
    /// The TTL of a provider whose TTL cookie neither sets nor reads.
    #[serde(
        default = "default_fallback_cache_ttl",
        deserialize_with = "deserialize_duration"
    )]
    pub fallback_ttl: Duration,
    /// The token floor; `0` or less is off.
    #[serde(default = "default_cache_min_tokens")]
    pub min_tokens: i64,
    /// The cost floor in dollars, for priced models; `0` or less is off.
    #[serde(default)]
    pub min_cost_usd: f64,
}

impl Default for CacheExpiryConfig {
    fn default() -> Self {
        Self {
            mode: CacheExpiryMode::default(),
            slack: default_cache_slack(),
            fallback_ttl: default_fallback_cache_ttl(),
            min_tokens: default_cache_min_tokens(),
            min_cost_usd: 0.0,
        }
    }
}

impl CacheExpiryConfig {
    /// How long before expiry a cache of `ttl` compacts:
    /// `min(slack, ttl / 5)`.
    #[must_use]
    pub fn effective_slack(&self, ttl: Duration) -> Duration {
        self.slack.min(ttl / 5)
    }

    fn invalid_reason(&self) -> Option<&'static str> {
        if self.slack.is_zero() {
            return Some("context_compaction.cache_expiry.slack must be positive");
        }
        if self.fallback_ttl.is_zero() {
            return Some("context_compaction.cache_expiry.fallback_ttl must be positive");
        }
        if !self.min_cost_usd.is_finite() {
            return Some("context_compaction.cache_expiry.min_cost_usd must be a finite number");
        }
        None
    }
}

/// Which idle sessions compact before their prompt cache expires.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CacheExpiryMode {
    /// None.
    #[default]
    Off,
    /// Those a scheduled job wakes only after the cache expires.
    Scheduled,
    /// Every idle session.
    Always,
}

const fn default_cache_slack() -> Duration {
    Duration::from_secs(5 * 60)
}
const fn default_fallback_cache_ttl() -> Duration {
    Duration::from_secs(30 * 60)
}
const fn default_cache_min_tokens() -> i64 {
    40_000
}

/// A `cache_ttl` as authored: a duration such as `"1h"`, where `"0s"` is a
/// cache that never expires. `None` when it does not parse.
#[must_use]
pub fn parse_cache_ttl(value: &str) -> Option<Duration> {
    parse_duration(value)
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ContextCompactionTrigger {
    Percent { percent: u8 },
    BufferTokens { buffer_tokens: u64 },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawContextCompactionConfig {
    #[serde(default = "yes", rename = "auto")]
    auto_compaction: bool,
    trigger: Option<ContextCompactionTrigger>,
    buffer_tokens: Option<u64>,
    #[serde(default = "default_summary")]
    max_summary_bytes: usize,
    #[serde(default = "default_keep_recent_tokens")]
    keep_recent_tokens: u64,
    #[serde(default)]
    cache_expiry: CacheExpiryConfig,
}

impl<'de> Deserialize<'de> for ContextCompactionConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawContextCompactionConfig::deserialize(deserializer)?;
        let trigger = match (raw.trigger, raw.buffer_tokens) {
            (Some(_), Some(_)) => {
                return Err(serde::de::Error::custom(
                    "trigger and buffer_tokens cannot both be set",
                ));
            }
            (Some(trigger), None) => trigger,
            (None, Some(buffer_tokens)) => ContextCompactionTrigger::BufferTokens { buffer_tokens },
            (None, None) => default_compaction_trigger(),
        };
        Ok(Self {
            auto_compaction: raw.auto_compaction,
            trigger,
            max_summary_bytes: raw.max_summary_bytes,
            keep_recent_tokens: raw.keep_recent_tokens,
            cache_expiry: raw.cache_expiry,
        })
    }
}

impl Default for ContextCompactionConfig {
    fn default() -> Self {
        Self {
            auto_compaction: true,
            trigger: default_compaction_trigger(),
            max_summary_bytes: default_summary(),
            keep_recent_tokens: default_keep_recent_tokens(),
            cache_expiry: CacheExpiryConfig::default(),
        }
    }
}
const fn default_compaction_trigger() -> ContextCompactionTrigger {
    ContextCompactionTrigger::Percent { percent: 70 }
}
const fn default_summary() -> usize {
    256 * 1024
}
const fn default_keep_recent_tokens() -> u64 {
    16_384
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTitleConfig {
    #[serde(default = "default_title_chars")]
    pub max_chars: usize,
    #[serde(default = "default_title_messages")]
    pub max_input_messages: usize,
    #[serde(default = "yes")]
    pub generate_on_first_turn: bool,
    #[serde(default = "yes")]
    pub fallback_to_input_excerpt: bool,
}
impl Default for SessionTitleConfig {
    fn default() -> Self {
        Self {
            max_chars: default_title_chars(),
            max_input_messages: default_title_messages(),
            generate_on_first_turn: true,
            fallback_to_input_excerpt: true,
        }
    }
}
const fn default_title_chars() -> usize {
    80
}
const fn default_title_messages() -> usize {
    4
}
const fn yes() -> bool {
    true
}

pub(crate) fn apply_settings(runtime: &mut EngineConfig, layer: &RawRuntimeLayer) {
    if let Some(value) = &layer.default_model {
        runtime.default_model = Some(value.clone());
    }
    if let Some(value) = &layer.small_model {
        runtime.small_model = Some(value.clone());
    }
    if let Some(value) = &layer.utility_model {
        runtime.utility_model = Some(value.clone());
    }
    if let Some(value) = &layer.server {
        runtime.server = value.clone();
    }
    if let Some(value) = layer.update {
        runtime.update = value;
    }
    if let Some(value) = layer.usage {
        runtime.usage = value;
    }
    if let Some(value) = &layer.tool_output {
        runtime.tool_output = value.clone();
    }
    if let Some(value) = &layer.shell_environment {
        runtime.shell_environment = value.clone();
    }
    if let Some(value) = &layer.processes {
        runtime.processes = value.clone();
    }
    if let Some(value) = &layer.subagent_output {
        runtime.subagent_output = value.clone();
    }
    if let Some(value) = &layer.agent_md {
        runtime.agent_md = value.clone();
    }
    if let Some(value) = &layer.loop_warning {
        runtime.loop_warning = value.clone();
    }
    if let Some(value) = &layer.approval {
        runtime.approval = value.clone();
    }
    if let Some(value) = layer.model_retry {
        runtime.model_retry = value;
    }
    if let Some(value) = layer.model_diagnostics {
        runtime.model_diagnostics = value;
    }
    if let Some(value) = &layer.context_compaction {
        runtime.context_compaction = value.clone();
    }
    if let Some(value) = &layer.session_title {
        runtime.session_title = value.clone();
    }
    if let Some(value) = &layer.delegation {
        runtime.delegation = value.clone();
    }
    if let Some(value) = &layer.messaging {
        runtime.messaging = value.clone();
    }
    if let Some(value) = &layer.producers {
        runtime.producers = value.clone();
    }
    if let Some(value) = &layer.memory {
        runtime.memory = value.clone();
    }
    if let Some(value) = &layer.cron {
        runtime.cron = value.clone();
    }
    if let Some(value) = &layer.deferred_tools {
        runtime.deferred_tools = value.clone();
    }
    if let Some(value) = &layer.notifications {
        runtime.notifications = value.clone();
    }
    if let Some(value) = &layer.acp {
        runtime.acp = value.clone();
    }
    if let Some(value) = &layer.agents {
        runtime.agents = value.clone();
    }
    if let Some(value) = &layer.public {
        runtime.public = value.clone();
    }
    if let Some(value) = &layer.share {
        runtime.share = value.clone();
    }
    if let Some(value) = layer.webhooks {
        runtime.webhooks = value;
    }
    if let Some(value) = layer.restart_recovery {
        runtime.restart_recovery = value;
    }
    if let Some(value) = layer.sessions {
        runtime.sessions = value;
    }
    if let Some(value) = layer.transfer {
        runtime.transfer = value;
    }
    if let Some(value) = &layer.speech {
        runtime.speech = Some(value.clone());
    }
    if let Some(value) = layer.mcp.as_ref().and_then(|mcp| mcp.idle_stop_after) {
        runtime.mcp_idle_stop_after = value;
    }
    if let Some(value) = &layer.skills {
        runtime.skills = value.clone();
    }
    if let Some(values) = &layer.headers {
        for (name, value) in values {
            if value.as_str().is_empty() {
                runtime.headers.remove(name);
            } else {
                runtime.headers.insert(name.clone(), value.clone());
            }
        }
    }
}

/// Whether the authored counts alone exceed `max_lines`.
fn kept_lines_overflow(max_lines: usize, head: Option<usize>, tail: Option<usize>) -> bool {
    head.unwrap_or(0).saturating_add(tail.unwrap_or(0)) > max_lines
}

fn kept_lines_empty((head, tail): (usize, usize)) -> bool {
    head + tail == 0
}

/// The model fields' structure (`docs/site/specs/model-fallback-lists.md`
/// sections 2 and 5): no list names a model or a field twice, and no field
/// reaches itself through the fields it names. Fields named but unset are a
/// runtime matter, reported by the agents that reach them.
fn validate_model_fields(runtime: &EngineConfig) -> Result<(), ConfigError> {
    for field in ModelField::ALL {
        let Some(models) = runtime.model_field(field) else {
            continue;
        };
        for (index, entry) in models.entries().iter().enumerate() {
            if models.entries()[..index]
                .iter()
                .any(|earlier| earlier.model == entry.model)
            {
                return Err(ConfigError::ModelFieldDuplicate {
                    field: field.name(),
                    entry: entry.model.to_string(),
                });
            }
        }
    }
    fn visit(
        runtime: &EngineConfig,
        field: ModelField,
        stack: &mut Vec<ModelField>,
    ) -> Result<(), ConfigError> {
        if let Some(start) = stack.iter().position(|seen| *seen == field) {
            let cycle = stack[start..]
                .iter()
                .chain(std::iter::once(&field))
                .map(|field| format!("`{}`", field.name()))
                .collect::<Vec<_>>()
                .join(" → ");
            return Err(ConfigError::ModelFieldCycle(cycle));
        }
        let Some(models) = runtime.model_field(field) else {
            return Ok(());
        };
        stack.push(field);
        for entry in models.entries() {
            if let ConfiguredModelRef::Field(named) = entry.model {
                visit(runtime, named, stack)?;
            }
        }
        stack.pop();
        Ok(())
    }
    for field in ModelField::ALL {
        visit(runtime, field, &mut Vec::new())?;
    }
    Ok(())
}

pub(crate) fn validate_runtime(runtime: &EngineConfig) -> Result<(), ConfigError> {
    validate_model_fields(runtime)?;
    validate_header_ownership(&runtime.headers, "global").map_err(ConfigError::HeaderOwnership)?;
    validate_header_limits(&runtime.headers).map_err(|_| {
        ConfigError::InvalidRuntime("headers exceed the header count or size limits")
    })?;
    for (invalid, reason) in [
        (
            runtime.server.host.is_empty() || runtime.server.host.len() > 255,
            "server.host must contain 1..255 bytes",
        ),
        (
            runtime
                .server
                .token
                .as_deref()
                .is_some_and(|token| !valid_daemon_token(token)),
            "server.token must be 43 base64url characters",
        ),
        (
            runtime
                .server
                .runtime_token
                .as_deref()
                .is_some_and(|token| !valid_daemon_token(token)),
            "server.runtime_token must be 43 base64url characters",
        ),
        (
            runtime.server.runtime_token.is_some()
                && runtime.server.runtime_token == runtime.server.token,
            "server.runtime_token must differ from server.token",
        ),
        (
            runtime
                .server
                .url
                .as_deref()
                .is_some_and(|url| !valid_daemon_url(url)),
            "server.url must be a ws:// or wss:// URL whose path is /ws",
        ),
        (
            runtime
                .server
                .page_url
                .as_deref()
                .is_some_and(|url| !valid_page_url(url)),
            "server.page_url must be an http:// or https:// URL with no query or fragment",
        ),
        (
            runtime.tool_output.max_lines == 0,
            "tool_output.max_lines must be positive",
        ),
        (
            runtime.tool_output.max_bytes == 0,
            "tool_output.max_bytes must be positive",
        ),
        (
            kept_lines_overflow(
                runtime.tool_output.max_lines,
                runtime.tool_output.head_lines,
                runtime.tool_output.tail_lines,
            ),
            "tool_output.head_lines plus tail_lines must not exceed max_lines",
        ),
        (
            kept_lines_empty(runtime.tool_output.kept_lines()),
            "tool_output.head_lines and tail_lines must keep at least one line",
        ),
        (
            runtime.subagent_output.max_lines == 0,
            "subagent_output.max_lines must be positive",
        ),
        (
            runtime.producers.max_body_bytes == 0
                || runtime.producers.max_body_bytes > PRODUCER_MAX_BODY_BYTES,
            "producers.max_body_bytes must be 1..=4194304",
        ),
        (
            runtime.subagent_output.max_bytes == 0
                || runtime.subagent_output.max_bytes > SUBAGENT_OUTPUT_MAX_BYTES,
            "subagent_output.max_bytes must be 1..=61440",
        ),
        (
            kept_lines_overflow(
                runtime.subagent_output.max_lines,
                runtime.subagent_output.head_lines,
                runtime.subagent_output.tail_lines,
            ),
            "subagent_output.head_lines plus tail_lines must not exceed max_lines",
        ),
        (
            kept_lines_empty(runtime.subagent_output.kept_lines()),
            "subagent_output.head_lines and tail_lines must keep at least one line",
        ),
        (
            runtime.model_retry.backoff_ceiling_ms == 0,
            "model_retry.backoff_ceiling_ms must be positive",
        ),
        (
            runtime.delegation.max_depth == 0,
            "delegation.max_depth must be positive",
        ),
        (
            runtime.delegation.max_concurrency == Some(0),
            "delegation.max_concurrency must be positive when set",
        ),
    ] {
        if invalid {
            return Err(ConfigError::InvalidRuntime(reason));
        }
    }
    let context = &runtime.context_compaction;
    let invalid_trigger = match &context.trigger {
        ContextCompactionTrigger::Percent { percent } => !(1..=99).contains(percent),
        ContextCompactionTrigger::BufferTokens { buffer_tokens } => *buffer_tokens == 0,
    };
    if invalid_trigger
        || context.max_summary_bytes == 0
        || context.max_summary_bytes > 2 * 1024 * 1024
    {
        return Err(ConfigError::InvalidRuntime(
            "context_compaction.trigger requires percent 1..99 or positive buffer_tokens; max_summary_bytes must be 1..2097152",
        ));
    }
    if let Some(reason) = runtime.context_compaction.cache_expiry.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.memory.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.cron.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.deferred_tools.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.notifications.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.processes.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.public.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.webhooks.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime
        .speech
        .as_ref()
        .and_then(SpeechConfig::invalid_reason)
    {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if let Some(reason) = runtime.acp.invalid_reason() {
        return Err(ConfigError::InvalidRuntime(reason));
    }
    if runtime.session_title.max_chars == 0 || runtime.session_title.max_input_messages == 0 {
        return Err(ConfigError::InvalidRuntime(
            "session_title.max_chars and max_input_messages must be positive",
        ));
    }
    for (id, provider) in &runtime.providers {
        provider
            .validate_for(id)
            .map_err(|source| ConfigError::Provider {
                provider: id.clone(),
                source,
            })?;
    }
    Ok(())
}

fn deserialize_optional_headers<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<HeaderName, SafeStaticHeaderValue>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_headers(deserializer).map(Some)
}
