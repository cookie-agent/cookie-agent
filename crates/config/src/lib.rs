//! Strict runtime configuration and Markdown agent documents.

mod agent_document;
mod agent_inherit;
mod agent_resolved;
mod agents;
mod cache;
mod error;
mod loader;
mod prompt_template;
mod runtime;
mod runtime_templates;
mod secure_fs;
mod skills;
mod toml_values;
mod tree;
mod wildcard;
mod writer;

pub use agent_document::{AgentDocument, AgentDocumentSource};
pub use agent_resolved::{ResolvedAgentDocument, ResolvedKey, ResolvedPrompt, resolve_for_reading};
pub use agents::{
    AcpDocumentSettings, AcpModelChoice, AgentFrontmatter, AgentLimits, AgentMaterializationInput,
    AgentMode, AgentModelFallback, AgentModelRef, AgentRegistry, BUILT_IN_APPROVAL_AGENT_ID,
    BUILT_IN_COMPACTION_AGENT_ID, BUILT_IN_TITLE_AGENT_ID, DEFAULT_MODEL_EXPRESSION,
    OFFICIAL_AGENTS_DIRECTORY, PARENT_MODEL_EXPRESSION, PermissionAction, PermissionEffect,
    PermissionKey, PermissionRule, PermissionValue, SMALL_MODEL_EXPRESSION,
    UTILITY_MODEL_EXPRESSION, official_agents_root,
};
pub use cache::{
    AnthropicCacheConfig, BedrockCacheConfig, CacheConfig, CacheLayer, CacheTtl, CacheTtls,
    OpenAiCacheConfig, OpenAiCacheMode, OpenAiPromptCacheRetention, OpenAiPromptCacheTtl,
    StructuralCacheConfig,
};
pub use error::ConfigError;
pub use loader::{
    ConfigLayerPaths, LoadedConfiguration, PendingAgent, load, load_from_tree, load_from_user_root,
};
pub use loader::{LoadedMcpServer, McpServerSource, sanitize_mcp_name};
pub use prompt_template::{
    DEFAULT_PROMPT_PLACEHOLDER, FOCUS_PLACEHOLDER, InternalPromptValues, render_internal_prompt,
};
pub use runtime::{
    AcpConfig, AcpSteeringMode, AgentMdConfig, AgentsConfig, ApprovalCacheTtl, ApprovalConfig,
    CacheExpiryConfig, CacheExpiryMode, ConfiguredModel, ConfiguredModelRef, ConfiguredModels,
    ContextCompactionConfig, ContextCompactionTrigger, CronConfig, DEFAULT_ROOT_AGENT_ID,
    DEFERRED_BUILTIN_GROUPS, DefaultPermissionMode, DeferredToolsConfig, DelegationConfig,
    EngineConfig, LoopWarningConfig, MAX_CONFIGURED_MODELS, McpConfig, McpOAuthConfig,
    McpOAuthSettings, McpServerConfig, McpServerScope, MemoryConfig, MessagingConfig,
    ModelDiagnosticsConfig, ModelField, ModelPricing, ModelRetryConfig, NotificationPreview,
    NotificationsConfig, PRODUCER_MAX_BODY_BYTES, PicoUsdPerMillion, PluginConfig, PluginsConfig,
    PricingConfig, ProcessesConfig, ProcessesOverride, ProducersConfig, PublicConfig,
    RestartRecoveryConfig, SPEECH_AUTH_METHODS, SUBAGENT_OUTPUT_MAX_BYTES, ScanWindow,
    ServerConfig, SessionArchiveConfig, SessionTitleConfig, SessionsConfig, ShareConfig,
    ShellEnvironmentConfig, ShellEnvironmentOverride, SkillsConfig, SpeechBackend, SpeechConfig,
    SpeechRecording, SubagentOutputConfig, ToolOutputConfig, TransferConfig, UpdateConfig,
    UsageConfig, WebhooksConfig, parse_cache_ttl, valid_daemon_token, valid_daemon_url,
    valid_page_url,
};
pub use runtime_templates::{
    AcpAgentConfig, RuntimeLaunch, RuntimeScope, RuntimeTemplateConfig, SESSION_ID_ENV,
    SESSION_ID_PLACEHOLDER,
};
pub use skills::{
    OFFICIAL_SKILLS_DIRECTORY, SkillAllowedTool, SkillContext, SkillDiagnostic, SkillDiscovery,
    SkillDocument, SkillFrontmatter, SkillRegistry, load_project_skills, load_skill_roots,
    load_skill_roots_with_official, load_user_skills, load_user_skills_with_official,
    official_skills_root, parse_skill_document, render_skill_listing,
};
pub use tree::{
    CONFIG_FILE, ConfigDocument, ConfigPath, ConfigTree, OFFICIAL_AGENTS_RECORD, template_name,
};
pub use wildcard::simple_wildcard_match;
pub use writer::{write_beside, write_server_tokens, write_tree};
