use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use cookie_agent_identity::AgentId;
use cookie_agent_identity::ProviderId;
use cookie_agent_models::ProviderDefinition;
use cookie_agent_protocol::paths;
use indexmap::IndexMap;
use serde::Deserialize as _;

use crate::{
    AgentDocument, AgentDocumentSource, AgentMdConfig, AgentRegistry, ApprovalConfig, ConfigError,
    ContextCompactionConfig, DelegationConfig, EngineConfig, LoopWarningConfig, MessagingConfig,
    ModelRetryConfig, ServerConfig, SessionTitleConfig, SubagentOutputConfig, ToolOutputConfig,
    agent_document::parse_agent,
    runtime::{RawRuntimeLayer, apply_settings, validate_runtime},
    toml_values::{
        SensitiveJsonValue, SensitiveProviderValues, SensitiveTomlValue,
        interpolate_provider_values, safe_toml_error, validate_toml_value, zeroize_toml_value,
    },
    tree::{CONFIG_FILE, ConfigDocument, ConfigPath, ConfigTree},
};

const BUILT_IN_CONFIG: &str = include_str!("defaults.toml");

#[derive(Clone, Debug)]
pub struct LoadedConfiguration {
    /// The settings tables of the authored `config.toml`; `[mcp]` and
    /// `[plugins]` decode onto the sibling fields instead. The field name
    /// reflects that the config file *is* the runtime settings. Keys are
    /// top-level, so `[messaging]` maps to `runtime.messaging`, not
    /// `[runtime.messaging]`.
    pub runtime: EngineConfig,
    pub agents: BTreeMap<AgentId, AgentDocument>,
    pub agent_presets: BTreeMap<String, BTreeMap<AgentId, AgentDocument>>,
    pub mcp_servers: BTreeMap<String, LoadedMcpServer>,
    pub user_mcp_servers: BTreeMap<String, crate::McpServerConfig>,
    pub plugins: IndexMap<String, crate::PluginConfig>,
    /// The `[runtimes.<id>]` templates, `local` included when authored.
    pub runtimes: BTreeMap<cookie_agent_identity::RuntimeId, crate::RuntimeTemplateConfig>,
    pub config_paths: ConfigLayerPaths,
    /// The revision of the documents this configuration was decoded from.
    pub revision: cookie_agent_identity::ConfigRevision,
    /// User skills, contributed by the global runtime.
    pub skills: crate::SkillRegistry,
    /// Why official agents were left out of `agents`: an entry of
    /// `official_agents/` that does not read, parse, or validate. Reported
    /// as configuration diagnostics; never a load error.
    pub official_agent_diagnostics: Vec<String>,
    /// The templates of the top level (`agents/_<name>.md` over
    /// `official_agents/_<name>.md`), by name without the `_`, which is
    /// also each document's `id` (`docs/site/specs/acp-onboarding.md`
    /// section 6.1). Never agents.
    pub templates: BTreeMap<AgentId, AgentDocument>,
    /// Each preset's templates: the top level's with the preset's own over
    /// them.
    pub preset_templates: BTreeMap<String, BTreeMap<AgentId, AgentDocument>>,
    /// Documents of the user's left out because what they inherit does not
    /// exist (yet), so clients can list them as unavailable.
    pub pending_agents: Vec<PendingAgent>,
}

/// An agent document of the user's left out because its `inherit` names a
/// document the tree does not hold (yet), such as an official agent before
/// the first refresh.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingAgent {
    pub id: AgentId,
    pub preset: Option<String>,
    /// The tree path it inherits.
    pub target: String,
    /// What the document itself writes, when it does.
    pub description: Option<String>,
    pub mode: Option<crate::AgentMode>,
}

#[derive(Clone, Debug, Default)]
pub struct ConfigLayerPaths {
    /// The user layer's `config.toml`, the only authored configuration file.
    pub user: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpServerSource {
    UserFile,
    Runtime,
}

#[derive(Clone, Debug)]
pub struct LoadedMcpServer {
    pub source: McpServerSource,
    pub config: crate::McpServerConfig,
}

/// One component of a published MCP tool name (`<server>_<tool>`).
#[must_use]
pub fn sanitize_mcp_name(name: &str) -> String {
    name.replace(
        |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'),
        "_",
    )
}

impl LoadedConfiguration {
    #[must_use]
    pub fn agent_registry(&self) -> AgentRegistry {
        AgentRegistry::from_validated(self.agents.clone())
            .with_templates(self.templates.clone())
            .with_pending(
                self.pending_agents
                    .iter()
                    .filter(|pending| pending.preset.is_none())
                    .cloned()
                    .collect(),
            )
    }

    #[must_use]
    pub fn agent_preset_registries(&self) -> BTreeMap<String, AgentRegistry> {
        self.agent_presets
            .iter()
            .map(|(name, agents)| {
                let templates = self
                    .preset_templates
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| self.templates.clone());
                // A preset's agents are the shared ones with its own over
                // them; so are the pending ones, minus those it replaces.
                let pending = self
                    .pending_agents
                    .iter()
                    .filter(|pending| match &pending.preset {
                        Some(preset) => preset == name,
                        None => !agents.contains_key(&pending.id),
                    })
                    .cloned()
                    .collect();
                (
                    name.clone(),
                    AgentRegistry::from_validated(agents.clone())
                        .with_templates(templates)
                        .with_pending(pending),
                )
            })
            .collect()
    }

    /// How runtime `runtime_id` captures the user's shell environment:
    /// `[shell_environment]` with `[runtimes.<runtime_id>.shell_environment]`'s
    /// keys in place of its own.
    #[must_use]
    pub fn shell_environment(&self, runtime_id: &str) -> crate::ShellEnvironmentConfig {
        let shell_environment = &self.runtime.shell_environment;
        self.runtimes
            .iter()
            .find(|(id, _)| id.as_str() == runtime_id)
            .map_or_else(
                || shell_environment.clone(),
                |(_, template)| shell_environment.overridden(&template.shell_environment),
            )
    }

    /// How runtime `runtime_id` starts the processes agents run:
    /// `[processes]` with `[runtimes.<runtime_id>.processes]`'s keys in place
    /// of its own.
    #[must_use]
    pub fn processes(&self, runtime_id: &str) -> crate::ProcessesConfig {
        let processes = &self.runtime.processes;
        self.runtimes
            .iter()
            .find(|(id, _)| id.as_str() == runtime_id)
            .map_or_else(
                || processes.clone(),
                |(_, template)| processes.overridden(&template.processes),
            )
    }
}

/// Loads the built-in defaults and the user layer, and discovers user skills.
/// Configuration has no workspace layer: `<cwd>/.cookie-agent/config.toml` and
/// `<cwd>/.cookie-agent/agents/` are never opened. Project skills are found by
/// each coding runtime for its own workspace when it starts.
pub fn load() -> Result<LoadedConfiguration, ConfigError> {
    let user = user_root();
    let mut loaded = load_from_user_root(user.as_deref())?;
    loaded.skills = crate::load_user_skills_with_official(loaded.runtime.skills.official)?;
    Ok(loaded)
}

/// Loads the built-in defaults and an explicit user layer root, primarily for
/// composition and adversarial tests. Skills are not discovered.
pub fn load_from_user_root(user_root: Option<&Path>) -> Result<LoadedConfiguration, ConfigError> {
    load_from_tree(&ConfigTree::read(user_root)?)
}

/// Decodes and validates the built-in defaults and the documents of `tree`
/// exactly as [`load_from_user_root`] does for the same files, without
/// touching the disk. Skills are not discovered.
pub fn load_from_tree(tree: &ConfigTree) -> Result<LoadedConfiguration, ConfigError> {
    let mut runtime = EngineConfig {
        default_model: None,
        small_model: None,
        utility_model: None,
        server: ServerConfig::default(),
        update: crate::UpdateConfig::default(),
        usage: crate::UsageConfig::default(),
        tool_output: ToolOutputConfig::default(),
        subagent_output: SubagentOutputConfig::default(),
        agent_md: AgentMdConfig::default(),
        loop_warning: LoopWarningConfig::default(),
        approval: ApprovalConfig::default(),
        model_retry: ModelRetryConfig::default(),
        model_diagnostics: Default::default(),
        context_compaction: ContextCompactionConfig::default(),
        session_title: SessionTitleConfig::default(),
        delegation: DelegationConfig::default(),
        messaging: MessagingConfig::default(),
        producers: crate::ProducersConfig::default(),
        memory: crate::MemoryConfig::default(),
        cron: crate::CronConfig::default(),
        deferred_tools: crate::DeferredToolsConfig::default(),
        notifications: crate::NotificationsConfig::default(),
        shell_environment: crate::ShellEnvironmentConfig::default(),
        processes: crate::ProcessesConfig::default(),
        acp: crate::AcpConfig::default(),
        skills: crate::SkillsConfig::default(),
        agents: crate::AgentsConfig::default(),
        transfer: crate::TransferConfig::default(),
        restart_recovery: crate::RestartRecoveryConfig::default(),
        sessions: crate::SessionsConfig::default(),
        speech: None,
        mcp_idle_stop_after: crate::runtime::McpIdleStop::default(),
        public: crate::PublicConfig::default(),
        share: crate::ShareConfig::default(),
        webhooks: crate::WebhooksConfig::default(),
        pricing: Default::default(),
        model_cache_ttls: BTreeMap::new(),
        headers: BTreeMap::new(),
        providers: BTreeMap::new(),
    };
    let mut agents = BTreeMap::new();
    let mut templates = BTreeMap::<AgentId, AgentDocument>::new();
    let mut preset_template_documents = BTreeMap::<String, BTreeMap<AgentId, AgentDocument>>::new();
    let mut pending_agents = Vec::new();
    let mut official_agent_diagnostics = Vec::new();
    let mut preset_agents = BTreeMap::<String, BTreeMap<AgentId, AgentDocument>>::new();
    let mut mcp_servers = BTreeMap::new();
    let mut user_mcp_servers = BTreeMap::new();
    let mut plugins = IndexMap::new();
    let mut runtimes = BTreeMap::new();
    let built_in_text =
        BUILT_IN_CONFIG.replace("${cookie_agent_version}", env!("CARGO_PKG_VERSION"));
    let built_in_path = Path::new("<built-in>/config.toml");
    let mut built_in_value = built_in_text.parse::<toml::Value>().map_err(|error| {
        ConfigError::Toml(format!(
            "{}: {}",
            built_in_path.display(),
            safe_toml_error(&built_in_text, &error)
        ))
    })?;
    interpolate_provider_values(&mut built_in_value, &mut Vec::new())?;
    let built_in_layer = decode_runtime_layer(&mut built_in_value, &built_in_text, built_in_path)?;
    apply_settings(&mut runtime, &built_in_layer);
    let config_path = tree.display_path(&ConfigPath::config());
    {
        if let Some((mut layer, source_text)) = tree
            .get(&ConfigPath::config())
            .map(|bytes| load_runtime(bytes, &config_path))
            .transpose()?
        {
            apply_settings(&mut runtime, &layer);
            if let Some(mcp) = layer.mcp.take() {
                for (name, config) in mcp.servers {
                    user_mcp_servers.insert(name.clone(), config.clone());
                    mcp_servers.insert(
                        name,
                        LoadedMcpServer {
                            source: McpServerSource::UserFile,
                            config,
                        },
                    );
                }
            }
            if let Some(layer_plugins) = layer.plugins.take() {
                plugins.extend(plugins_in_authored_order(layer_plugins, &source_text).map(
                    |(name, config)| {
                        (
                            name,
                            (config, config_path.clone(), Arc::clone(&source_text)),
                        )
                    },
                ));
            }
            if let Some(templates) = layer.runtimes.take() {
                runtimes = crate::runtime_templates::validate_runtime_templates(templates)?;
            }
            let authored = (!layer.providers.is_empty())
                .then(|| source_text.parse::<toml_edit::DocumentMut>().ok())
                .flatten();
            for (id, mut value) in std::mem::take(&mut layer.providers) {
                let json = SensitiveJsonValue::from_toml(value.take());
                let mut provider =
                    ProviderDefinition::deserialize(json.value()).map_err(|error| {
                        config_decode_error(
                            &config_path,
                            None,
                            &format!("provider `{id}`: {error}"),
                        )
                    })?;
                if let Some(provider_table) = authored
                    .as_ref()
                    .and_then(|document| document.get("providers")?.get(id.as_str()))
                {
                    restore_variant_order(&mut provider, provider_table);
                }
                runtime.providers.insert(id, provider);
            }
        }
        if runtime.agents.official {
            official_agent_diagnostics.extend(tree.official_agent_errors().iter().cloned());
            for (id, bytes) in tree.official_agents() {
                let path = tree.root().map_or_else(
                    || PathBuf::from(crate::OFFICIAL_AGENTS_DIRECTORY).join(format!("{id}.md")),
                    |root| crate::official_agents_root(root).join(format!("{id}.md")),
                );
                match parse_agent(id.clone(), bytes, AgentDocumentSource::BuiltIn, &path) {
                    // An official agent carries its whole prompt: what a
                    // user's `{{default_prompt}}` stands for.
                    Ok(document) if crate::prompt_template::uses_default_prompt(&document.body) => {
                        official_agent_diagnostics.push(format!(
                            "official agent `{id}` was left out: an official agent's prompt \
                             never uses `{{{{default_prompt}}}}`"
                        ));
                    }
                    Ok(mut document) => {
                        document.official = true;
                        document.official_version = tree.official_version(id).map(str::to_owned);
                        agents.insert(id.clone(), document);
                    }
                    Err(error) => official_agent_diagnostics
                        .push(format!("official agent `{id}` was left out: {error}")),
                }
            }
            for (name, bytes) in tree.official_templates() {
                let id = AgentId::new(name).expect("a template's name is an agent ID");
                let path = tree.root().map_or_else(
                    || PathBuf::from(crate::OFFICIAL_AGENTS_DIRECTORY).join(format!("_{name}.md")),
                    |root| crate::official_agents_root(root).join(format!("_{name}.md")),
                );
                match parse_agent(id.clone(), bytes, AgentDocumentSource::BuiltIn, &path) {
                    Ok(document) if crate::prompt_template::uses_default_prompt(&document.body) => {
                        official_agent_diagnostics.push(format!(
                            "official template `_{name}` was left out: an official template's \
                             prompt never uses `{{{{default_prompt}}}}`"
                        ));
                    }
                    Ok(mut document) => {
                        document.official = true;
                        document.official_version =
                            tree.official_template_version(name).map(str::to_owned);
                        templates.insert(id, document);
                    }
                    Err(error) => official_agent_diagnostics
                        .push(format!("official template `_{name}` was left out: {error}")),
                }
            }
        }
        // A document's `{{default_prompt}}` is the prompt of the agent it
        // replaces: for one in `agents/`, the official agent's; for one in a
        // preset, the agent `agents/` ends up with, the user's own (already
        // expanded) over the official one. So the top level loads first.
        let officials = agents.clone();
        let official_templates = templates.clone();
        let documents = tree
            .documents()
            .filter_map(|(path, bytes)| match path.document() {
                ConfigDocument::Agent { preset, id } => Some((path, bytes, preset, id, false)),
                ConfigDocument::Template { preset, name } => {
                    Some((path, bytes, preset, name, true))
                }
                ConfigDocument::Config => None,
            })
            .collect::<Vec<_>>();
        for top_level in [true, false] {
            for (path, bytes, preset, id, template) in &documents {
                if preset.is_none() != top_level {
                    continue;
                }
                let id = AgentId::new(*id).expect("validated agent path");
                if *template {
                    let merged = match crate::agent_inherit::resolve(
                        tree,
                        path.as_str(),
                        bytes,
                        runtime.agents.official,
                    )? {
                        crate::agent_inherit::Resolved::AsWritten => None,
                        crate::agent_inherit::Resolved::Merged(merged) => Some(merged),
                        crate::agent_inherit::Resolved::Missing(target) => {
                            official_agent_diagnostics.push(format!(
                                "template `_{id}` was left out: it inherits `{target}`, which \
                                 there is no document for (yet)"
                            ));
                            continue;
                        }
                    };
                    let mut document = parse_agent(
                        id.clone(),
                        merged.as_deref().unwrap_or(bytes),
                        AgentDocumentSource::User,
                        &tree.display_path(path),
                    )?;
                    let replaced = if top_level {
                        &official_templates
                    } else {
                        &templates
                    };
                    if let Some(diagnostic) = resolve_default_prompt(&mut document, replaced) {
                        official_agent_diagnostics.push(diagnostic);
                    }
                    match preset {
                        None => templates.insert(id, document),
                        Some(preset) => {
                            // A preset exists while it has any document.
                            preset_agents.entry((*preset).to_owned()).or_default();
                            preset_template_documents
                                .entry((*preset).to_owned())
                                .or_default()
                                .insert(id, document)
                        }
                    };
                    continue;
                }
                let merged = match crate::agent_inherit::resolve(
                    tree,
                    path.as_str(),
                    bytes,
                    runtime.agents.official,
                )? {
                    crate::agent_inherit::Resolved::AsWritten => None,
                    crate::agent_inherit::Resolved::Merged(merged) => Some(merged),
                    crate::agent_inherit::Resolved::Missing(target) => {
                        official_agent_diagnostics.push(format!(
                            "agent `{id}` was left out: it inherits `{target}`, which there is \
                             no document for (yet)"
                        ));
                        if let Some(preset) = preset {
                            preset_agents.entry((*preset).to_owned()).or_default();
                        }
                        let (description, mode) = written_description_and_mode(bytes);
                        pending_agents.push(PendingAgent {
                            id,
                            preset: preset.map(str::to_owned),
                            target,
                            description,
                            mode,
                        });
                        continue;
                    }
                };
                let mut document = parse_agent(
                    id.clone(),
                    merged.as_deref().unwrap_or(bytes),
                    AgentDocumentSource::User,
                    &tree.display_path(path),
                )?;
                let replaced = if top_level { &officials } else { &agents };
                if let Some(diagnostic) = resolve_default_prompt(&mut document, replaced) {
                    official_agent_diagnostics.push(diagnostic);
                }
                match preset {
                    None => agents.insert(id, document),
                    Some(preset) => preset_agents
                        .entry((*preset).to_owned())
                        .or_default()
                        .insert(id, document),
                };
            }
        }
        for preset in tree.empty_presets() {
            preset_agents.entry(preset.to_owned()).or_default();
        }
    }
    runtime.acp.agents = crate::runtime_templates::validate_shared_acp_agents(std::mem::take(
        &mut runtime.acp.authored_agents,
    ))?;
    // An official agent the user did not replace must validate on its own;
    // one that does not is left out rather than failing the load.
    loop {
        let invalid = agents.values().find_map(|document| {
            document
                .official
                .then(|| AgentRegistry::validate_one(document, &agents).err())
                .flatten()
                .map(|error| (document.id.clone(), error))
        });
        let Some((id, error)) = invalid else {
            break;
        };
        agents.remove(&id);
        official_agent_diagnostics.push(format!("official agent `{id}` was left out: {error}"));
    }
    AgentRegistry::validate_ref(&agents)?;
    // A template validates as an agent of the registry it serves would: an
    // official one that does not is left out, one of the user's fails the
    // load as any document of theirs.
    templates.retain(
        |name, document| match AgentRegistry::validate_one(document, &agents) {
            Ok(()) => true,
            Err(error) if document.official => {
                official_agent_diagnostics
                    .push(format!("official template `_{name}` was left out: {error}"));
                false
            }
            Err(_) => true,
        },
    );
    for document in templates.values() {
        if !document.official {
            AgentRegistry::validate_one(document, &agents)?;
        }
    }
    let preset_templates = preset_template_documents
        .into_iter()
        .map(|(preset, documents)| {
            let mut effective = templates.clone();
            effective.extend(documents);
            let agents = preset_agents.get(&preset).map_or_else(
                || agents.clone(),
                |own| {
                    let mut all = agents.clone();
                    all.extend(own.clone());
                    all
                },
            );
            for document in effective.values() {
                AgentRegistry::validate_one(document, &agents)?;
            }
            Ok((preset, effective))
        })
        .collect::<Result<BTreeMap<_, _>, ConfigError>>()?;
    let agent_presets = preset_agents
        .into_iter()
        .map(|(preset, documents)| {
            let mut effective = agents.clone();
            effective.extend(documents);
            AgentRegistry::validate_ref(&effective)?;
            Ok((preset, effective))
        })
        .collect::<Result<_, ConfigError>>()?;
    runtime.pricing.models = runtime
        .providers
        .iter()
        .flat_map(|(provider_id, provider)| {
            let prices: Vec<_> = match provider {
                ProviderDefinition::ModelsDev(provider) | ProviderDefinition::ChatGpt(provider) => {
                    provider
                        .model_overrides
                        .iter()
                        .filter_map(|(id, model)| model.pricing.map(|pricing| (id, pricing)))
                        .collect()
                }
                ProviderDefinition::Custom(provider) => provider
                    .models
                    .iter()
                    .filter_map(|(id, model)| model.pricing.map(|pricing| (id, pricing)))
                    .collect(),
            };
            prices.into_iter().map(|(id, pricing)| {
                (
                    cookie_agent_identity::ModelKey::new(provider_id.clone(), id.clone())
                        .expect("validated model IDs"),
                    pricing,
                )
            })
        })
        .collect();
    runtime.model_cache_ttls = model_cache_ttls(&runtime.providers)?;
    validate_runtime(&runtime)?;
    let mut prefixes = BTreeMap::new();
    for (name, server) in &mcp_servers {
        server.config.validate_top_level(name)?;
        if let Some(other) = prefixes.insert(sanitize_mcp_name(name), name) {
            return Err(ConfigError::McpServer {
                server: name.clone(),
                reason: format!(
                    "collides with `{other}` after name sanitization; rename one in `{}`",
                    config_path.display()
                ),
            });
        }
    }
    for (name, (plugin, path, text)) in &plugins {
        if let Some(field) = plugin.invalid_field(name) {
            return Err(config_decode_error(
                path,
                Some(text),
                &format!("plugin `{name}`: invalid field `{field}`"),
            ));
        }
    }
    let plugins = plugins
        .into_iter()
        .map(|(name, (config, _, _))| (name, config))
        .collect();
    Ok(LoadedConfiguration {
        runtime,
        agents,
        agent_presets,
        mcp_servers,
        user_mcp_servers,
        plugins,
        runtimes,
        config_paths: ConfigLayerPaths {
            user: tree.root().map(|root| root.join(CONFIG_FILE)),
        },
        revision: tree.revision(),
        skills: crate::SkillRegistry::default(),
        official_agent_diagnostics,
        templates,
        preset_templates,
        pending_agents,
    })
}

/// The `description` and `mode` a document writes itself, read leniently:
/// it was left out before the strict parser saw it.
fn written_description_and_mode(bytes: &[u8]) -> (Option<String>, Option<crate::AgentMode>) {
    let Ok((yaml, _)) = crate::agent_document::split_document(bytes, Path::new("")) else {
        return (None, None);
    };
    let Ok(serde_yaml::Value::Mapping(mapping)) = serde_yaml::from_str::<serde_yaml::Value>(&yaml)
    else {
        return (None, None);
    };
    let description = mapping
        .get("description")
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(str::to_owned);
    let mode = mapping
        .get("mode")
        .and_then(|mode| serde_yaml::from_value::<crate::AgentMode>(mode.clone()).ok());
    (description, mode)
}

fn plugins_in_authored_order(
    mut plugins: crate::PluginsConfig,
    source_text: &str,
) -> impl Iterator<Item = (String, crate::PluginConfig)> {
    let document = source_text
        .parse::<toml_edit::DocumentMut>()
        .expect("validated TOML reparses for plugin ordering");
    let names: Vec<String> = document
        .get("plugins")
        .and_then(toml_edit::Item::as_table)
        .map(|table| table.iter().map(|(name, _)| name.to_owned()).collect())
        .unwrap_or_default();
    names.into_iter().filter_map(move |name| {
        plugins
            .plugins
            .shift_remove(&name)
            .map(|config| (name, config))
    })
}

/// Puts each model's variants back in the order the file wrote them. The
/// TOML-to-JSON conversion that feeds serde sorts table keys, and the order is
/// the one the effort pickers and the effort scale use.
fn restore_variant_order(provider: &mut ProviderDefinition, provider_table: &toml_edit::Item) {
    fn reorder<V>(
        variants: &mut indexmap::IndexMap<cookie_agent_identity::VariantId, V>,
        model_table: Option<&toml_edit::Item>,
    ) {
        let Some(written) = model_table
            .and_then(|model| model.get("variants"))
            .and_then(toml_edit::Item::as_table_like)
        else {
            return;
        };
        let position = |id: &cookie_agent_identity::VariantId| {
            written
                .iter()
                .position(|(name, _)| name == id.as_str())
                .unwrap_or(usize::MAX)
        };
        variants.sort_by_cached_key(|id, _| position(id));
    }
    let models = provider_table.get("models");
    match provider {
        ProviderDefinition::Custom(custom) => {
            for (id, model) in &mut custom.models {
                reorder(
                    &mut model.variants,
                    models.and_then(|models| models.get(id.as_str())),
                );
            }
        }
        ProviderDefinition::ModelsDev(managed) | ProviderDefinition::ChatGpt(managed) => {
            for (id, model) in &mut managed.model_overrides {
                reorder(
                    &mut model.variants,
                    models.and_then(|models| models.get(id.as_str())),
                );
            }
        }
    }
}

fn load_runtime(bytes: &[u8], path: &Path) -> Result<(RawRuntimeLayer, Arc<str>), ConfigError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ConfigError::Toml(format!("{}: content is not UTF-8", path.display())))?;
    let value = text.parse::<toml::Value>().map_err(|error| {
        ConfigError::Toml(format!(
            "{}: {}",
            path.display(),
            safe_toml_error(text, &error)
        ))
    })?;
    let mut value = SensitiveTomlValue::new(value);
    validate_toml_value(value.value()).map_err(|_| {
        ConfigError::Toml(format!(
            "{}: TOML resource limit or unsupported datetime exceeded",
            path.display()
        ))
    })?;
    interpolate_provider_values(value.value_mut(), &mut Vec::new())?;
    let layer = decode_runtime_layer(value.value_mut(), text, path)?;
    Ok((layer, Arc::from(text)))
}

fn decode_runtime_layer(
    value: &mut toml::Value,
    text: &str,
    path: &Path,
) -> Result<RawRuntimeLayer, ConfigError> {
    const ALLOWED: &[&str] = &[
        "default_model",
        "small_model",
        "utility_model",
        "server",
        "update",
        "usage",
        "tool_output",
        "subagent_output",
        "agent_md",
        "loop_warning",
        "approval",
        "model_retry",
        "model_diagnostics",
        "context_compaction",
        "session_title",
        "delegation",
        "messaging",
        "producers",
        "memory",
        "cron",
        "deferred_tools",
        "notifications",
        "shell_environment",
        "processes",
        "acp",
        "skills",
        "agents",
        "transfer",
        "restart_recovery",
        "sessions",
        "speech",
        "public",
        "share",
        "webhooks",
        "headers",
        "mcp",
        "plugins",
        "runtimes",
        "providers",
    ];
    let table = value.as_table_mut().ok_or_else(|| {
        ConfigError::Toml(format!("{}: top level must be a table", path.display()))
    })?;
    if table.contains_key("schema_version") {
        return Err(ConfigError::ConfigSchemaRemoved {
            path: path.to_owned(),
            line: key_line(text, "schema_version").unwrap_or(1),
        });
    }
    if let Some(key) = table.keys().find(|key| !ALLOWED.contains(&key.as_str())) {
        return Err(ConfigError::Toml(format!(
            "{} line {}: unknown top-level field `{key}`; remove it",
            path.display(),
            key_line(text, key).unwrap_or(1)
        )));
    }
    // Serde can decode a struct from a positional array, but these are tables.
    for key in ["usage", "update"] {
        if table.get(key).is_some_and(|value| !value.is_table()) {
            return Err(ConfigError::Toml(format!(
                "{}: `{key}` must be a table",
                path.display()
            )));
        }
    }
    if table
        .get("context_compaction")
        .and_then(toml::Value::as_table)
        .is_some_and(|context| {
            context.contains_key("trigger") && context.contains_key("buffer_tokens")
        })
    {
        return Err(ConfigError::Toml(format!(
            "{}: context_compaction.trigger and context_compaction.buffer_tokens cannot both be set",
            path.display()
        )));
    }
    let providers = match table.remove("providers") {
        None => SensitiveProviderValues::new(),
        Some(toml::Value::Table(values)) => values
            .into_iter()
            .map(|(id, value)| {
                let value = SensitiveTomlValue::new(value);
                ProviderId::new(id).map(|id| (id, value)).map_err(|_| {
                    ConfigError::Toml(format!("{}: invalid provider ID", path.display()))
                })
            })
            .collect::<Result<_, _>>()?,
        Some(mut other) => {
            zeroize_toml_value(&mut other);
            return Err(ConfigError::Toml(format!(
                "{}: `providers` must be a table",
                path.display()
            )));
        }
    };
    let owned = std::mem::replace(value, toml::Value::Table(Default::default()));
    let json = SensitiveJsonValue::from_toml(owned);
    let mut layer = RawRuntimeLayer::deserialize(json.value())
        .map_err(|error| config_decode_error(path, Some(text), &error.to_string()))?;
    layer.providers = providers;
    Ok(layer)
}

fn config_decode_error(path: &Path, text: Option<&str>, message: &str) -> ConfigError {
    let field = extract_serde_field(message, "unknown field")
        .map(|field| (field, "unknown field"))
        .or_else(|| {
            extract_serde_field(message, "missing field").map(|field| (field, "missing field"))
        })
        .or_else(|| {
            extract_serde_field(message, "invalid field").map(|field| (field, "invalid field"))
        });
    let detail = field.as_ref().map_or_else(
        || "malformed configuration content".to_owned(),
        |(field, kind)| {
            let line = text.and_then(|text| key_line(text, field));
            let advice = match *kind {
                "unknown field" => "remove it",
                "missing field" => "add it",
                "invalid field" => "fix it",
                _ => unreachable!("known configuration diagnostic kind"),
            };
            match line {
                Some(line) => format!("line {line}: {kind} `{field}`; {advice}"),
                None => format!("{kind} `{field}`; {advice}"),
            }
        },
    );
    ConfigError::Toml(format!("{}: {detail}", path.display()))
}

fn extract_serde_field(message: &str, marker: &str) -> Option<String> {
    let rest = message.split_once(marker)?.1.trim_start();
    let quote = rest.chars().next()?;
    if !matches!(quote, '`' | '\'' | '"') {
        return None;
    }
    rest[quote.len_utf8()..]
        .split_once(quote)
        .map(|(field, _)| field.to_owned())
}

fn key_line(text: &str, key: &str) -> Option<usize> {
    text.lines()
        .position(|line| {
            line.split_once('=')
                .is_some_and(|(candidate, _)| candidate.trim().trim_matches('"') == key)
        })
        .map(|index| index + 1)
}

fn user_root() -> Option<PathBuf> {
    paths::user_data_root().ok()
}

/// Puts the prompt of the agent `document` replaces, its ID's entry of
/// `replaced`, in place of its `{{default_prompt}}`. Without one,
/// `compaction` keeps the placeholder for the prompt this build carries, and
/// any other agent drops it, which the returned diagnostic says.
fn resolve_default_prompt(
    document: &mut crate::AgentDocument,
    replaced: &BTreeMap<AgentId, crate::AgentDocument>,
) -> Option<String> {
    if !crate::prompt_template::uses_default_prompt(&document.body) {
        return None;
    }
    if let Some(base) = replaced.get(&document.id) {
        document.inherit_prompt(base);
        return None;
    }
    if document.id.as_str() == crate::BUILT_IN_COMPACTION_AGENT_ID {
        return None;
    }
    document.drop_default_prompt();
    Some(format!(
        "agent `{}` uses `{{{{default_prompt}}}}`, but there is no official agent `{}` yet: \
         its prompt goes without it",
        document.id, document.id
    ))
}

/// Each model's authored `cache_ttl`, checked.
fn model_cache_ttls(
    providers: &BTreeMap<cookie_agent_identity::ProviderId, ProviderDefinition>,
) -> Result<BTreeMap<cookie_agent_identity::ModelKey, std::time::Duration>, ConfigError> {
    let mut ttls = BTreeMap::new();
    for (provider_id, provider) in providers {
        let authored: Vec<_> = match provider {
            ProviderDefinition::ModelsDev(provider) | ProviderDefinition::ChatGpt(provider) => {
                provider
                    .model_overrides
                    .iter()
                    .filter_map(|(id, model)| model.cache_ttl.as_ref().map(|ttl| (id, ttl)))
                    .collect()
            }
            ProviderDefinition::Custom(provider) => provider
                .models
                .iter()
                .filter_map(|(id, model)| model.cache_ttl.as_ref().map(|ttl| (id, ttl)))
                .collect(),
        };
        for (id, ttl) in authored {
            let duration = crate::runtime::parse_cache_ttl(ttl).ok_or_else(|| {
                ConfigError::Toml(format!(
                    "providers.{provider_id}.models.{id}.cache_ttl must be an integer followed by ms, s, m, h, or d"
                ))
            })?;
            ttls.insert(
                cookie_agent_identity::ModelKey::new(provider_id.clone(), id.clone())
                    .expect("validated model IDs"),
                duration,
            );
        }
    }
    Ok(ttls)
}
