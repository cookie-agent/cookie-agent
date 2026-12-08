use std::collections::BTreeMap;

use cookie_agent_config::{
    AgentDocument, AgentDocumentSource, AgentFrontmatter, AgentLimits, AgentMode,
    AgentModelFallback, AgentModelRef, AgentRegistry as ConfigAgentRegistry,
    BUILT_IN_COMPACTION_AGENT_ID, PermissionAction, PermissionEffect, PermissionValue,
};
use cookie_agent_config::{ConfiguredModelRef, ConfiguredModels, ModelField};
use cookie_agent_identity::{AgentId as IdentityAgentId, ConfiguredVariantRef, ModelKey};
use cookie_agent_models::{CompiledModelRuntime, compiler::CompiledModelStatus};
use cookie_agent_protocol::{
    AgentDescriptor, AgentId, AgentModelEntryStatus, AgentModelProblem, AgentUnavailable,
    AgentUnavailableReason, ModelSelection,
};
use indexmap::IndexMap;
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::EngineError;

/// The agent test builds synthesize when no document can run as a root.
#[cfg(any(test, feature = "test-support"))]
const TEST_DEFAULT_AGENT_ID: &str = "default";

#[derive(Clone, Debug)]
pub(crate) struct ResolvedAgent {
    pub document: AgentDocument,
    pub resolved_fallback: Vec<ResolvedAgentFallback>,
    /// The configuration fields (`default_model`, `small_model`,
    /// `utility_model`) that entries of `models` name but that are not set; those entries are
    /// skipped. Sorted, without repeats.
    pub unset_models: Vec<&'static str>,
    pub runnable_as_root: bool,
    /// The runtimes that offer an ACP agent; `None` for the daemon's own
    /// agents.
    pub acp: Option<AcpOffers>,
    /// Why it cannot run now (`docs/site/specs/acp-onboarding.md` section
    /// 8.1); `None` when it can.
    pub unavailable: Option<AgentUnavailable>,
}

/// The template an ACP agent with no document of its own runs
/// (`docs/site/specs/acp-onboarding.md` section 6.3): `_acp.md`.
pub(crate) const ACP_TEMPLATE: &str = "acp";

/// The most `entries` an unavailable agent reports.
const MAX_UNAVAILABLE_ENTRIES: usize = 32;

/// An ACP agent on one runtime that declares it
/// (`docs/site/specs/acp-agents.md` section 3): what a session that
/// attaches that runtime runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RuntimeAgent {
    /// The agent's ID: the document that runs the declaration
    /// (`acp.agent`), else the declaration's key. A runtime's own list
    /// has the declaration's key.
    pub id: AgentId,
    pub runtime: cookie_agent_protocol::RuntimeId,
    /// The declaration: its key on the runtime.
    pub agent: AgentId,
    /// The runtime's description of it.
    pub description: String,
    pub enabled: bool,
    /// Whether its runtime is connected, or started on demand.
    pub connected: bool,
    /// What it offered when it last started there.
    pub known: crate::runtime::acp::options::KnownAgent,
}

impl RuntimeAgent {
    /// Whether a session or a delegation can use it now.
    pub(crate) fn available(&self) -> bool {
        self.enabled && self.connected
    }
}

/// The runtimes that offer one ACP agent, in runtime ID order
/// (`docs/site/specs/acp-agents.md` section 15, naming of 2026-10-23): those
/// that declare what its document's `acp.agent` names (addendum of
/// 2026-10-25).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AcpOffers {
    pub id: AgentId,
    pub offers: Vec<RuntimeAgent>,
}

impl AcpOffers {
    /// The IDs of the runtimes that offer it.
    pub(crate) fn runtimes(&self) -> Vec<cookie_agent_protocol::RuntimeId> {
        self.offers
            .iter()
            .map(|offer| offer.runtime.clone())
            .collect()
    }

    /// The declaration it runs: the key its runtimes declare.
    pub(crate) fn declaration(&self) -> &AgentId {
        self.offers.first().map_or(&self.id, |offer| &offer.agent)
    }

    /// Whether some runtime that offers it could run it now.
    pub(crate) fn any_available(&self) -> bool {
        self.offers.iter().any(RuntimeAgent::available)
    }

    /// The agent on the runtime that runs it for a session that attaches
    /// `attached`, in attach order
    /// (`docs/site/specs/acp-several-runtimes.md` section 3.1):
    /// `recorded`, the runtime its ACP session started on, while attached;
    /// else `chosen`, the runtime the user chose; else the first attached
    /// runtime that offers it and can run it. Refused, saying why, when the
    /// runtime it must run on does not offer it, is away, or has it
    /// disabled: it never moves to another.
    pub(crate) fn place(
        &self,
        attached: &[cookie_agent_protocol::RuntimeId],
        recorded: Option<&cookie_agent_protocol::RuntimeId>,
        chosen: Option<&cookie_agent_protocol::RuntimeId>,
    ) -> Result<RuntimeAgent, String> {
        let on = |runtime: &cookie_agent_protocol::RuntimeId, why: &str| {
            let Some(offer) = self.offers.iter().find(|offer| &offer.runtime == runtime) else {
                return Err(format!(
                    "`{}` runs on runtime `{runtime}` {why}, which no longer offers it; start a \
                     new session to run it on another: {}",
                    self.id,
                    join_runtimes(&self.runtimes())
                ));
            };
            self.usable(offer)
        };
        if let Some(recorded) = recorded.filter(|recorded| attached.contains(recorded)) {
            return on(recorded, "for this session");
        }
        if let Some(chosen) = chosen {
            if !attached.contains(chosen) {
                return Err(format!(
                    "`{}` is to run on runtime `{chosen}`, which this session does not attach",
                    self.id
                ));
            }
            return on(chosen, "as chosen");
        }
        let offering = attached
            .iter()
            .filter_map(|runtime| self.offers.iter().find(|offer| &offer.runtime == runtime))
            .collect::<Vec<_>>();
        if let Some(offer) = offering.iter().find(|offer| offer.available()) {
            return Ok((*offer).clone());
        }
        match offering.first() {
            Some(offer) => self.usable(offer),
            None => Err(format!(
                "`{}` needs a runtime that offers it attached: {}",
                self.id,
                join_runtimes(&self.runtimes())
            )),
        }
    }

    /// `offer`, when its runtime can run the agent now.
    fn usable(&self, offer: &RuntimeAgent) -> Result<RuntimeAgent, String> {
        if !offer.enabled {
            return Err(format!(
                "ACP agent `{}` is disabled on runtime `{}`",
                self.id, offer.runtime
            ));
        }
        if !offer.connected {
            return Err(format!(
                "ACP agent `{}` is unavailable: runtime `{}` is not connected",
                self.id, offer.runtime
            ));
        }
        Ok(offer.clone())
    }
}

/// `a, b, c`.
pub(crate) fn join_runtimes(runtimes: &[cookie_agent_protocol::RuntimeId]) -> String {
    runtimes
        .iter()
        .map(cookie_agent_protocol::RuntimeId::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Debug)]
pub(crate) enum ResolvedAgentFallback {
    Selection {
        selection: ModelSelection,
        cache: Option<cookie_agent_config::CacheConfig>,
    },
    ParentModel {
        /// Replaces the variant of the owner run's model when set.
        variant: Option<cookie_agent_identity::ConfiguredVariantRef>,
        cache: Option<cookie_agent_config::CacheConfig>,
    },
}

/// The values of `${default_model}`, `${small_model}`, and
/// `${utility_model}`: the configuration's fields of those names.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ModelVariables<'a> {
    pub default_model: Option<&'a ConfiguredModels>,
    pub small_model: Option<&'a ConfiguredModels>,
    pub utility_model: Option<&'a ConfiguredModels>,
}

/// One model of a model field's expansion, its variant as configured
/// (`None`: the model's default variant).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExpandedModel {
    pub model: ModelKey,
    pub variant: Option<ConfiguredVariantRef>,
}

impl<'a> ModelVariables<'a> {
    pub(crate) fn of(config: &'a cookie_agent_config::EngineConfig) -> Self {
        Self {
            default_model: config.default_model.as_ref(),
            small_model: config.small_model.as_ref(),
            utility_model: config.utility_model.as_ref(),
        }
    }

    fn field(&self, field: ModelField) -> Option<&'a ConfiguredModels> {
        match field {
            ModelField::Default => self.default_model,
            ModelField::Small => self.small_model,
            ModelField::Utility => self.utility_model,
        }
    }

    /// The models of `field` in order, with `variant` (an entry's override)
    /// applied by `docs/site/specs/model-fallback-lists.md` section 4, each
    /// model once. The fields found unset on the way are added to `unset`.
    pub(crate) fn expand(
        &self,
        models: &CompiledModelRuntime,
        field: ModelField,
        variant: Option<&ConfiguredVariantRef>,
        unset: &mut Vec<&'static str>,
    ) -> Vec<ExpandedModel> {
        let mut expanded = self.expand_field(models, field, &mut Vec::new(), unset);
        apply_variant_override(models, &mut expanded, variant);
        expanded
    }

    /// [`Self::expand`] as selections, each variant resolved.
    pub(crate) fn selections(
        &self,
        models: &CompiledModelRuntime,
        field: ModelField,
        variant: Option<&ConfiguredVariantRef>,
        unset: &mut Vec<&'static str>,
    ) -> Vec<ModelSelection> {
        self.expand(models, field, variant, unset)
            .into_iter()
            .map(|expanded| ModelSelection {
                variant: resolve_variant(models, &expanded.model, expanded.variant.as_ref()),
                model: expanded.model,
            })
            .collect()
    }

    fn expand_field(
        &self,
        models: &CompiledModelRuntime,
        field: ModelField,
        stack: &mut Vec<ModelField>,
        unset: &mut Vec<&'static str>,
    ) -> Vec<ExpandedModel> {
        // The configuration refuses cycles; one reached anyway adds nothing.
        if stack.contains(&field) {
            return Vec::new();
        }
        let Some(configured) = self.field(field) else {
            unset.push(field.name());
            return Vec::new();
        };
        stack.push(field);
        let mut expanded = Vec::new();
        for entry in configured.entries() {
            match &entry.model {
                ConfiguredModelRef::Model(model) => expanded.push(ExpandedModel {
                    model: model.clone(),
                    variant: entry.variant.clone(),
                }),
                ConfiguredModelRef::Field(named) => {
                    let mut inner = self.expand_field(models, *named, stack, unset);
                    apply_variant_override(models, &mut inner, entry.variant.as_ref());
                    expanded.extend(inner);
                }
            }
        }
        stack.pop();
        let mut seen = std::collections::BTreeSet::new();
        expanded.retain(|expanded| seen.insert(expanded.model.clone()));
        expanded
    }
}

/// Gives `variant` to each model of `expanded` that has no variant of its
/// own and has a variant of that name (`base` every model has).
fn apply_variant_override(
    models: &CompiledModelRuntime,
    expanded: &mut [ExpandedModel],
    variant: Option<&ConfiguredVariantRef>,
) {
    let Some(variant) = variant else {
        return;
    };
    for model in expanded.iter_mut().filter(|model| model.variant.is_none()) {
        let has_variant = match variant {
            ConfiguredVariantRef::Base => true,
            ConfiguredVariantRef::Named(id) => models.model_has_variant(&model.model, id),
        };
        if has_variant {
            model.variant = Some(variant.clone());
        }
    }
}

/// The variant `variant` selects of `model`: its default variant when
/// absent.
fn resolve_variant(
    models: &CompiledModelRuntime,
    model: &ModelKey,
    variant: Option<&ConfiguredVariantRef>,
) -> Option<cookie_agent_identity::VariantId> {
    match variant {
        None => models
            .model(model)
            .and_then(|model| model.model.default_variant.clone()),
        Some(ConfiguredVariantRef::Base) => None,
        Some(ConfiguredVariantRef::Named(id)) => Some(id.clone()),
    }
}

#[derive(Clone, Debug)]
pub struct AgentRegistry {
    preset: Option<String>,
    /// `[agents] default`: the agent a new root session starts with when
    /// nothing chooses one, and a run falls back to when its own is gone.
    default_agent: AgentId,
    agents: BTreeMap<AgentId, ResolvedAgent>,
    descriptors: Vec<AgentDescriptor>,
}

impl AgentRegistry {
    pub(crate) fn agents(&self) -> &BTreeMap<AgentId, ResolvedAgent> {
        &self.agents
    }

    pub(crate) fn resolve(
        authored: &ConfigAgentRegistry,
        models: &CompiledModelRuntime,
        preset: Option<String>,
        runtime_agents: &[RuntimeAgent],
        variables: ModelVariables<'_>,
        #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_mut))]
        mut default_agent: AgentId,
    ) -> Result<Self, EngineError> {
        let mut documents = built_in_internal_documents()?;
        // An ACP agent's document is an agent only while a runtime declares
        // the agent.
        documents.extend(
            authored
                .documents()
                .iter()
                .filter(|(_, document)| document.frontmatter.acp.is_none())
                .map(|(id, document)| (id.clone(), document.clone())),
        );
        let mut agents = BTreeMap::new();
        // Every runtime that declares an ID offers that declaration.
        let mut offered = BTreeMap::<AgentId, Vec<RuntimeAgent>>::new();
        for runtime_agent in runtime_agents {
            offered
                .entry(runtime_agent.agent.clone())
                .or_default()
                .push(runtime_agent.clone());
        }
        for offers in offered.values_mut() {
            offers.sort_by(|left, right| left.runtime.cmp(&right.runtime));
        }
        // A document with an `acp` block runs the declaration it names
        // while a runtime declares it; a declared ID no document has is an
        // agent with the default document. A daemon agent of the same ID
        // wins; the configuration status names the ignored declarations.
        let mut acp_agents = Vec::new();
        // ACP documents whose declaration no runtime has: listed, not agents.
        let mut not_offered = Vec::new();
        for document in authored.documents().values() {
            let Some(settings) = &document.frontmatter.acp else {
                continue;
            };
            let Some(offers) = offered.get(settings.declaration(&document.id)) else {
                not_offered.push(document.clone());
                continue;
            };
            let offers = AcpOffers {
                id: document.id.clone(),
                offers: offers
                    .iter()
                    .map(|offer| RuntimeAgent {
                        id: document.id.clone(),
                        ..offer.clone()
                    })
                    .collect(),
            };
            acp_agents.push((document.clone(), offers));
        }
        for (id, offers) in offered {
            if documents.contains_key(&id) || authored.get(&id).is_some() {
                continue;
            }
            let offers = AcpOffers { id, offers };
            let document = match authored.template(ACP_TEMPLATE) {
                Some(template) => templated_acp_document(template, &offers)?,
                None => runtime_agent_default_document(&offers)?,
            };
            acp_agents.push((document, offers));
        }
        for (document, offers) in acp_agents {
            // Whether it can run depends on the session's runtimes: it is
            // a root choice while some runtime could run it.
            let runnable_as_root = offers.any_available()
                && document.frontmatter.enabled
                && matches!(
                    document.frontmatter.mode,
                    AgentMode::Primary | AgentMode::All
                );
            let unavailable = if !document.frontmatter.enabled {
                Some(unavailable(AgentUnavailableReason::Disabled))
            } else if !offers.offers.iter().any(|offer| offer.enabled) {
                Some(unavailable(AgentUnavailableReason::AcpDeclarationDisabled))
            } else if !offers.any_available() {
                Some(unavailable(AgentUnavailableReason::AcpRuntimesUnavailable))
            } else {
                None
            };
            agents.insert(
                offers.id.clone(),
                ResolvedAgent {
                    document,
                    resolved_fallback: vec![ResolvedAgentFallback::Selection {
                        selection: cookie_agent_protocol::acp_model_selection(&offers.id),
                        cache: None,
                    }],
                    unset_models: Vec::new(),
                    runnable_as_root,
                    acp: Some(offers),
                    unavailable,
                },
            );
        }
        for document in documents.into_values() {
            let id = document.id.clone();
            let mut resolved_fallback = Vec::new();
            let mut unset_models = Vec::new();
            for fallback in &document.frontmatter.models {
                match &fallback.model {
                    AgentModelRef::ParentModel => {
                        resolved_fallback.push(ResolvedAgentFallback::ParentModel {
                            variant: fallback.variant.clone(),
                            cache: fallback.cache.clone(),
                        });
                    }
                    AgentModelRef::Model(model_key) => {
                        resolved_fallback.push(ResolvedAgentFallback::Selection {
                            selection: ModelSelection {
                                model: model_key.clone(),
                                variant: resolve_variant(
                                    models,
                                    model_key,
                                    fallback.variant.as_ref(),
                                ),
                            },
                            cache: fallback.cache.clone(),
                        });
                    }
                    variable @ (AgentModelRef::DefaultModel
                    | AgentModelRef::SmallModel
                    | AgentModelRef::UtilityModel) => {
                        // The field's models in its place; an unset field
                        // adds none, and the agent reports it to set.
                        let field = variable.field().expect("a model field's variable");
                        resolved_fallback.extend(
                            variables
                                .selections(
                                    models,
                                    field,
                                    fallback.variant.as_ref(),
                                    &mut unset_models,
                                )
                                .into_iter()
                                .map(|selection| ResolvedAgentFallback::Selection {
                                    selection,
                                    cache: fallback.cache.clone(),
                                }),
                        );
                    }
                }
            }
            unset_models.sort_unstable();
            unset_models.dedup();
            // A chain names each model once: an entry resolving to a model an
            // earlier one already did (`${default_model}` and the key it
            // names) adds nothing.
            let mut seen = std::collections::BTreeSet::new();
            resolved_fallback.retain(|fallback| match fallback {
                ResolvedAgentFallback::Selection { selection, .. } => {
                    seen.insert(selection.model.clone())
                }
                ResolvedAgentFallback::ParentModel { .. } => true,
            });
            let available = resolved_fallback
                .iter()
                .filter_map(|fallback| match fallback {
                    ResolvedAgentFallback::Selection { selection, .. } => Some(selection),
                    ResolvedAgentFallback::ParentModel { .. } => None,
                })
                .any(|selection| selection_available(models, selection));
            let runnable_as_root = document.frontmatter.enabled
                && matches!(
                    document.frontmatter.mode,
                    AgentMode::Primary | AgentMode::All
                )
                && available;
            let parent_model = resolved_fallback
                .iter()
                .any(|fallback| matches!(fallback, ResolvedAgentFallback::ParentModel { .. }));
            let unavailable = if !document.frontmatter.enabled {
                Some(unavailable(AgentUnavailableReason::Disabled))
            } else if !available && !parent_model && !document.frontmatter.models.is_empty() {
                // An agent with no `models` runs on its parent's model.
                Some(AgentUnavailable {
                    reason: AgentUnavailableReason::NoModel,
                    target: None,
                    entries: model_entry_statuses(&document, models, variables),
                })
            } else {
                None
            };
            agents.insert(
                id,
                ResolvedAgent {
                    document,
                    resolved_fallback,
                    unset_models,
                    runnable_as_root,
                    acp: None,
                    unavailable,
                },
            );
        }
        // Test builds only: the engine's tests were written on an agent the
        // engine synthesized when no document could run as a root. Daemons
        // supply none (`docs/site/specs/machines-on-demand.md` section 2.1).
        #[cfg(any(test, feature = "test-support"))]
        if !agents.values().any(|agent| agent.runnable_as_root) {
            // `${default_model}` first, then the first available model.
            let mut unset_models = Vec::new();
            let configured = variables
                .selections(models, ModelField::Default, None, &mut unset_models)
                .into_iter()
                .find(|selection| selection_available(models, selection));
            let first = first_available_selection(models)
                .filter(|first| configured.as_ref().is_none_or(|c| c.model != first.model));
            let resolved_fallback = configured
                .iter()
                .chain(first.iter())
                .map(|selection| ResolvedAgentFallback::Selection {
                    selection: selection.clone(),
                    cache: None,
                })
                .collect::<Vec<_>>();
            if !resolved_fallback.is_empty() {
                let document = built_in_default_document(first.as_ref())?;
                default_agent = document.id.clone();
                agents.insert(
                    document.id.clone(),
                    ResolvedAgent {
                        document,
                        resolved_fallback,
                        unset_models,
                        runnable_as_root: true,
                        acp: None,
                        unavailable: None,
                    },
                );
            }
        }
        let mut descriptors = agents
            .iter()
            .map(|(id, agent)| AgentDescriptor {
                id: id.clone(),
                preset: preset.clone(),
                description: agent.document.frontmatter.description.clone(),
                mode: agent.document.frontmatter.mode,
                enabled: agent.document.frontmatter.enabled,
                runnable_as_root: agent.runnable_as_root,
                resolved_fallback: agent
                    .resolved_fallback
                    .iter()
                    .filter_map(|fallback| match fallback {
                        ResolvedAgentFallback::Selection { selection, .. } => {
                            Some(selection.clone())
                        }
                        ResolvedAgentFallback::ParentModel { .. } => None,
                    })
                    .collect(),
                delegation_targets: delegation_targets(
                    &agent.document.id,
                    &agent.document.frontmatter.permissions,
                    &agents,
                ),
                unset_models: agent
                    .unset_models
                    .iter()
                    .map(|field| (*field).to_owned())
                    .collect(),
                official: agent.document.official,
                official_version: agent.document.official_version.clone(),
                runtime: agent.acp.as_ref().and_then(|acp| match &acp.offers[..] {
                    [offer] => Some(agent_runtime(offer, &agent.document)),
                    _ => None,
                }),
                runtimes: agent
                    .acp
                    .iter()
                    .flat_map(|acp| {
                        acp.offers
                            .iter()
                            .map(|offer| agent_runtime(offer, &agent.document))
                    })
                    .collect(),
                unavailable: agent.unavailable.clone(),
            })
            .collect::<Vec<_>>();
        // Documents that are no agent now, listed so clients can say why
        // (`docs/site/specs/acp-onboarding.md` section 8.1).
        for document in not_offered {
            if agents.contains_key(&document.id) {
                continue;
            }
            descriptors.push(listed_only_descriptor(
                &document.id,
                preset.as_ref(),
                &document.frontmatter.description,
                document.frontmatter.mode,
                document.frontmatter.enabled,
                document.official,
                AgentUnavailable {
                    reason: if document.frontmatter.enabled {
                        AgentUnavailableReason::AcpNotOffered
                    } else {
                        AgentUnavailableReason::Disabled
                    },
                    target: None,
                    entries: Vec::new(),
                },
            ));
        }
        for pending in authored.pending() {
            if agents.contains_key(&pending.id)
                || descriptors
                    .iter()
                    .any(|descriptor| descriptor.id == pending.id)
            {
                continue;
            }
            descriptors.push(listed_only_descriptor(
                &pending.id,
                preset.as_ref(),
                pending
                    .description
                    .as_deref()
                    .unwrap_or("An agent whose inherited document is not there yet"),
                pending.mode.unwrap_or(AgentMode::All),
                true,
                false,
                AgentUnavailable {
                    reason: AgentUnavailableReason::InheritMissing,
                    target: Some(pending.target.clone()),
                    entries: Vec::new(),
                },
            ));
        }
        descriptors.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(Self {
            preset,
            default_agent,
            agents,
            descriptors,
        })
    }

    pub(crate) fn get(&self, id: &AgentId) -> Option<&ResolvedAgent> {
        self.agents.get(id)
    }

    pub(crate) fn descriptors(&self) -> &[AgentDescriptor] {
        &self.descriptors
    }

    pub(crate) fn preset(&self) -> Option<&str> {
        self.preset.as_deref()
    }

    /// `[agents] default`, whether or not an agent of that ID can run.
    pub(crate) fn default_agent(&self) -> &AgentId {
        &self.default_agent
    }

    /// The delegation rules of its agents that reach no agent yet: a named
    /// target no agent has, and a pattern that matches no eligible agent.
    /// Either may be an ACP agent a runtime has not reported (or a typo);
    /// the configuration loads, and the diagnostic clears once a runtime
    /// reports a matching agent.
    /// The diagnostics of the agents and of their `models` entries: the
    /// delegation ones, then an authored agent's entries naming a field that
    /// is not set.
    pub(crate) fn diagnostics(&self) -> Vec<String> {
        let mut diagnostics = self.delegation_diagnostics();
        for (id, agent) in &self.agents {
            if agent.unset_models.is_empty()
                || (agent.document.source == AgentDocumentSource::BuiltIn
                    && !agent.document.official)
            {
                continue;
            }
            let fields = agent
                .unset_models
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(" and ");
            let verb = if agent.unset_models.len() == 1 {
                "is"
            } else {
                "are"
            };
            diagnostics.push(if agent.resolved_fallback.is_empty() {
                format!("agent `{id}` has no model: {fields} {verb} not set")
            } else {
                format!("agent `{id}` skips a `models` entry: {fields} {verb} not set")
            });
        }
        for (id, agent) in &self.agents {
            if let (Some(offers), Some(settings)) = (&agent.acp, &agent.document.frontmatter.acp) {
                diagnostics.extend(acp_document_diagnostics(id, offers, settings));
            }
        }
        diagnostics
    }

    pub(crate) fn delegation_diagnostics(&self) -> Vec<String> {
        let mut diagnostics = Vec::new();
        for (id, agent) in &self.agents {
            let Some(PermissionValue::Resources(resources)) =
                agent.document.frontmatter.permissions.get(
                    &cookie_agent_config::PermissionKey::any(PermissionAction::SUBAGENT),
                )
            else {
                continue;
            };
            for (resource, effect) in resources {
                if *effect == PermissionEffect::Deny {
                    continue;
                }
                let pattern = resource.as_str();
                if pattern.contains('*') || pattern.contains('?') {
                    let single = IndexMap::from([(
                        cookie_agent_config::PermissionKey::any(PermissionAction::SUBAGENT),
                        PermissionValue::Resources(IndexMap::from([(resource.clone(), *effect)])),
                    )]);
                    if delegation_targets(id, &single, &self.agents).is_empty() {
                        diagnostics.push(format!(
                            "agent `{id}` delegates to `{pattern}`, which matches no agent yet: \
                             no enabled subagent document matches it and no connected runtime \
                             reports an agent it matches"
                        ));
                    }
                } else if AgentId::new(pattern)
                    .is_ok_and(|target| !self.agents.contains_key(&target))
                {
                    diagnostics.push(format!(
                        "agent `{id}` delegates to `{pattern}`, which is not known yet: no \
                         agent document has that ID and no connected runtime reports it"
                    ));
                }
            }
        }
        diagnostics
    }
}

/// The diagnostics of an ACP agent's document: `models` entries naming a
/// variable, which name cookie's models, and `acp.config` setting the
/// model or effort option, which `models` decide. The option IDs are those
/// the agent last offered on a runtime; before it has offered any, the
/// model option is `model`.
fn acp_document_diagnostics(
    id: &AgentId,
    offers: &AcpOffers,
    settings: &cookie_agent_config::AcpDocumentSettings,
) -> Vec<String> {
    use crate::runtime::acp::options::{document_models, effort_option, model_option};

    let mut diagnostics = settings
        .models
        .iter()
        .filter_map(cookie_agent_config::AcpModelChoice::variable)
        .map(|variable| {
            format!(
                "agent `{id}` skips a `models` entry: `{variable}` names one of cookie's models, \
                 and an ACP agent's entries name values of its own model option"
            )
        })
        .collect::<Vec<_>>();
    if document_models(settings).is_empty() {
        return diagnostics;
    }
    let mut decided = std::collections::BTreeSet::new();
    let mut known = false;
    for offer in &offers.offers {
        known |= !offer.known.options.is_empty();
        decided.extend(model_option(&offer.known.options).map(|option| option.id.clone()));
        decided.extend(effort_option(&offer.known.options).map(|option| option.id.clone()));
    }
    if !known {
        decided.insert("model".to_owned());
    }
    for option in settings.config.keys().filter(|key| decided.contains(*key)) {
        diagnostics.push(format!(
            "agent `{id}` sets `{option}` in `acp.config` and names `models`: `models` takes \
             precedence for the agent's model and effort, so `acp.config.{option}` is ignored"
        ));
    }
    diagnostics
}

/// The built-in internal agent documents: `compaction` alone, the
/// last-resort fallback for a daemon with neither an authored nor an
/// official `compaction` document (`docs/site/specs/machines-on-demand.md`
/// section 2.1). `approval` and `title` come from the official agents only;
/// without them, their calls fail safely.
///
/// It declares `max_output_tokens: 0`, so it inherits the owner run's
/// document cap at execution time, and stays on the run's model, whose
/// prompt cache the session keeps warm.
fn built_in_internal_documents() -> Result<BTreeMap<AgentId, AgentDocument>, EngineError> {
    let document = built_in_internal_document(
        BUILT_IN_COMPACTION_AGENT_ID,
        "Built-in context compaction agent",
        "{{default_prompt}}\n",
        &[AgentModelRef::ParentModel],
        AgentLimits {
            timeout_ms: 180_000,
            max_output_tokens: 0,
        },
    )?;
    #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_mut))]
    let mut documents = BTreeMap::from([(document.id.clone(), document)]);
    // Test builds only: the official `approval` and `title`, as the
    // engine's tests ran on built-in ones; daemons get them from the
    // official agents.
    #[cfg(any(test, feature = "test-support"))]
    // Their timeouts match the official documents'.
    for (id, description, body, timeout_ms) in [
        (
            cookie_agent_config::BUILT_IN_APPROVAL_AGENT_ID,
            "Approval reviewer (test builds)",
            include_str!("test_agents/approval.md"),
            60_000,
        ),
        (
            cookie_agent_config::BUILT_IN_TITLE_AGENT_ID,
            "Session titles (test builds)",
            include_str!("test_agents/title.md"),
            30_000,
        ),
    ] {
        let document = built_in_internal_document(
            id,
            description,
            body,
            &[AgentModelRef::UtilityModel, AgentModelRef::ParentModel],
            AgentLimits {
                timeout_ms,
                max_output_tokens: 0,
            },
        )?;
        documents.insert(document.id.clone(), document);
    }
    Ok(documents)
}

fn built_in_internal_document(
    id: &str,
    description: &str,
    body: &str,
    models: &[AgentModelRef],
    limits: AgentLimits,
) -> Result<AgentDocument, EngineError> {
    let id = IdentityAgentId::new(id).map_err(|_| EngineError::RuntimeCompileFailed)?;
    let body = body.to_owned();
    let frontmatter = AgentFrontmatter {
        description: description.to_owned(),
        mode: AgentMode::Internal,
        enabled: true,
        models: models
            .iter()
            .map(|model| AgentModelFallback {
                model: model.clone(),
                variant: None,
                cache: None,
            })
            .collect(),
        limits,
        permissions: IndexMap::new(),
        agent_md: None,
        acp: None,
        exposure: Default::default(),
    };
    let document_fingerprint = fingerprint(
        "cookie-agent/built-in-internal-agent-document/v2",
        &(id.as_str(), &frontmatter, &body),
    )?;
    let prompt_fingerprint = fingerprint("cookie-agent/system-prompt/v1", &body)?;
    Ok(AgentDocument {
        id,
        frontmatter,
        body,
        source: AgentDocumentSource::BuiltIn,
        official: false,
        official_version: None,
        document_fingerprint,
        prompt_fingerprint,
    })
}

fn unavailable(reason: AgentUnavailableReason) -> AgentUnavailable {
    AgentUnavailable {
        reason,
        target: None,
        entries: Vec::new(),
    }
}

/// The descriptor of a document that is no agent now: never runnable.
#[allow(clippy::too_many_arguments)]
fn listed_only_descriptor(
    id: &AgentId,
    preset: Option<&String>,
    description: &str,
    mode: AgentMode,
    enabled: bool,
    official: bool,
    unavailable: AgentUnavailable,
) -> AgentDescriptor {
    AgentDescriptor {
        id: id.clone(),
        preset: preset.cloned(),
        description: description.to_owned(),
        mode,
        enabled,
        runnable_as_root: false,
        resolved_fallback: Vec::new(),
        delegation_targets: Vec::new(),
        runtime: None,
        runtimes: Vec::new(),
        unset_models: Vec::new(),
        official,
        official_version: None,
        unavailable: Some(unavailable),
    }
}

/// Why each `models` entry of `document` gives no available model, for an
/// agent that has none (`docs/site/specs/acp-onboarding.md` section 8.1).
fn model_entry_statuses(
    document: &AgentDocument,
    models: &CompiledModelRuntime,
    variables: ModelVariables<'_>,
) -> Vec<AgentModelEntryStatus> {
    let mut entries = Vec::new();
    for fallback in &document.frontmatter.models {
        match &fallback.model {
            AgentModelRef::ParentModel => {}
            AgentModelRef::Model(model) => {
                let selection = ModelSelection {
                    model: model.clone(),
                    variant: resolve_variant(models, model, fallback.variant.as_ref()),
                };
                entries.extend(
                    selection_problem(models, &selection).map(|(problem, variant)| {
                        AgentModelEntryStatus {
                            entry: model.to_string(),
                            model: Some(model.clone()),
                            problem,
                            variant,
                        }
                    }),
                );
            }
            variable @ (AgentModelRef::DefaultModel
            | AgentModelRef::SmallModel
            | AgentModelRef::UtilityModel) => {
                let field = variable.field().expect("a model field's variable");
                let written = format!("${{{}}}", field.name());
                let mut unset = Vec::new();
                let selections =
                    variables.selections(models, field, fallback.variant.as_ref(), &mut unset);
                unset.sort_unstable();
                unset.dedup();
                for name in unset {
                    entries.push(AgentModelEntryStatus {
                        entry: if name == field.name() {
                            written.clone()
                        } else {
                            format!("{written} → ${{{name}}}")
                        },
                        model: None,
                        problem: AgentModelProblem::FieldUnset,
                        variant: None,
                    });
                }
                for selection in selections {
                    entries.extend(selection_problem(models, &selection).map(
                        |(problem, variant)| AgentModelEntryStatus {
                            entry: written.clone(),
                            model: Some(selection.model.clone()),
                            problem,
                            variant,
                        },
                    ));
                }
            }
        }
    }
    entries.truncate(MAX_UNAVAILABLE_ENTRIES);
    entries
}

/// Why `selection` is not available, with the variant when that is why.
fn selection_problem(
    models: &CompiledModelRuntime,
    selection: &ModelSelection,
) -> Option<(AgentModelProblem, Option<String>)> {
    match models.model_status(&selection.model) {
        None => return Some((AgentModelProblem::ModelNotOffered, None)),
        Some(CompiledModelStatus::CredentialsUnavailable) => {
            return Some((AgentModelProblem::ProviderNotConnected, None));
        }
        Some(CompiledModelStatus::SetupUnavailable) => {
            return Some((AgentModelProblem::ProviderNeedsSetup, None));
        }
        Some(CompiledModelStatus::Available) => {}
    }
    let model = models.model(&selection.model)?;
    selection
        .variant
        .as_ref()
        .filter(|variant| !model.model.variants.contains_key(*variant))
        .map(|variant| {
            (
                AgentModelProblem::VariantNotOffered,
                Some(variant.to_string()),
            )
        })
}

/// The document of an ACP agent with none of its own, from the `_acp`
/// template (`docs/site/specs/acp-onboarding.md` section 6.3): the
/// template's frontmatter and prompt, the agent's ID, and the first
/// offering runtime's description when it has one.
fn templated_acp_document(
    template: &AgentDocument,
    agent: &AcpOffers,
) -> Result<AgentDocument, EngineError> {
    let mut frontmatter = template.frontmatter.clone();
    if let Some(description) = agent
        .offers
        .iter()
        .map(|offer| offer.description.trim())
        .find(|description| !description.is_empty())
    {
        description.clone_into(&mut frontmatter.description);
    }
    // It runs its own declaration, whatever the template names.
    let mut acp = frontmatter.acp.take().unwrap_or_default();
    acp.agent = None;
    frontmatter.acp = Some(acp);
    let document_fingerprint = fingerprint(
        "cookie-agent/templated-acp-document/v1",
        &(
            agent.id.as_str(),
            &frontmatter,
            template.document_fingerprint.as_str(),
        ),
    )?;
    Ok(AgentDocument {
        id: agent.id.clone(),
        frontmatter,
        body: template.body.clone(),
        source: template.source,
        official: false,
        official_version: None,
        document_fingerprint,
        prompt_fingerprint: template.prompt_fingerprint.clone(),
    })
}

/// How a client sees `offer`: with the options a new session of it starts
/// with under `document`.
fn agent_runtime(
    offer: &RuntimeAgent,
    document: &AgentDocument,
) -> cookie_agent_protocol::AgentRuntime {
    cookie_agent_protocol::AgentRuntime {
        runtime_id: offer.runtime.clone(),
        agent: offer.agent.clone(),
        available: offer.available(),
        options: crate::runtime::acp::options::starting_view(
            &offer.known.options,
            &document.frontmatter.acp.clone().unwrap_or_default(),
        ),
        input_media: offer.known.input_media.clone(),
    }
}

/// The document of an ACP agent the daemon has none for
/// (`docs/site/specs/acp-agents.md` section 4): mode `all`, the first
/// offering runtime's description, no rules of its own, and an empty body.
fn runtime_agent_default_document(agent: &AcpOffers) -> Result<AgentDocument, EngineError> {
    let description = agent
        .offers
        .iter()
        .map(|offer| offer.description.trim())
        .find(|description| !description.is_empty())
        .map_or_else(
            || {
                format!(
                    "ACP agent `{}` on {}",
                    agent.id,
                    join_runtimes(&agent.runtimes())
                )
            },
            str::to_owned,
        );
    let frontmatter = AgentFrontmatter {
        description,
        mode: AgentMode::All,
        enabled: true,
        models: Vec::new(),
        limits: AgentLimits::default(),
        permissions: IndexMap::new(),
        agent_md: None,
        acp: Some(cookie_agent_config::AcpDocumentSettings::default()),
        exposure: Default::default(),
    };
    let body = String::new();
    let document_fingerprint = fingerprint(
        "cookie-agent/runtime-agent-document/v1",
        &(agent.id.as_str(), &frontmatter, &body),
    )?;
    let prompt_fingerprint = fingerprint("cookie-agent/system-prompt/v1", &body)?;
    Ok(AgentDocument {
        id: agent.id.clone(),
        frontmatter,
        body,
        source: AgentDocumentSource::BuiltIn,
        official: false,
        official_version: None,
        document_fingerprint,
        prompt_fingerprint,
    })
}

/// The built-in `default` agent: `${default_model}`, then `first`, the
/// first available model, when it is another model.
#[cfg(any(test, feature = "test-support"))]
fn built_in_default_document(first: Option<&ModelSelection>) -> Result<AgentDocument, EngineError> {
    let id = IdentityAgentId::new(TEST_DEFAULT_AGENT_ID)
        .map_err(|_| EngineError::RuntimeCompileFailed)?;
    let body = "You are a coding agent. Help the user inspect, understand, and modify software safely and precisely.\n".to_owned();
    let models = std::iter::once(AgentModelFallback {
        model: AgentModelRef::DefaultModel,
        variant: None,
        cache: None,
    })
    .chain(first.map(|selection| AgentModelFallback {
        model: AgentModelRef::Model(selection.model.clone()),
        variant: selection.variant.clone().map(ConfiguredVariantRef::Named),
        cache: None,
    }))
    .collect();
    let frontmatter = AgentFrontmatter {
        exposure: Default::default(),
        description: "Built-in default coding agent".to_owned(),
        mode: AgentMode::Primary,
        enabled: true,
        models,
        limits: AgentLimits::default(),
        permissions: built_in_default_permissions()?,
        agent_md: None,
        acp: None,
    };
    let document_fingerprint = fingerprint(
        "cookie-agent/built-in-default-document/v3",
        &(id.as_str(), &frontmatter, &body),
    )?;
    let prompt_fingerprint = fingerprint("cookie-agent/system-prompt/v1", &body)?;
    Ok(AgentDocument {
        id,
        frontmatter,
        body,
        source: AgentDocumentSource::BuiltIn,
        official: false,
        official_version: None,
        document_fingerprint,
        prompt_fingerprint,
    })
}

fn fingerprint(
    domain: &str,
    value: &impl Serialize,
) -> Result<cookie_agent_models::Sha256Digest, EngineError> {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    hasher.update(serde_json::to_vec(value).map_err(|_| EngineError::RuntimeCompileFailed)?);
    cookie_agent_models::Sha256Digest::new(format!("{:x}", hasher.finalize()))
        .map_err(|_| EngineError::RuntimeCompileFailed)
}

#[cfg(any(test, feature = "test-support"))]
fn built_in_default_permissions()
-> Result<IndexMap<cookie_agent_config::PermissionKey, PermissionValue>, EngineError> {
    let definitions = [
        (
            PermissionAction::READ,
            "tool_result:*",
            PermissionEffect::Allow,
        ),
        (PermissionAction::READ, "*?*", PermissionEffect::Allow),
        (PermissionAction::WRITE, "*", PermissionEffect::Ask),
        (PermissionAction::BASH, "*", PermissionEffect::Ask),
        (PermissionAction::SUBAGENT, "*", PermissionEffect::Ask),
        (PermissionAction::READ, "/*", PermissionEffect::Ask),
        (PermissionAction::READ, ".env", PermissionEffect::Deny),
        (PermissionAction::READ, "*/.env", PermissionEffect::Deny),
        (PermissionAction::READ, ".env.*", PermissionEffect::Deny),
        (PermissionAction::READ, "*/.env.*", PermissionEffect::Deny),
        (
            PermissionAction::READ,
            ".env.example",
            PermissionEffect::Allow,
        ),
        (
            PermissionAction::READ,
            "*/.env.example",
            PermissionEffect::Allow,
        ),
        (
            PermissionAction::READ,
            "store-v3.json",
            PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "*/store-v3.json",
            PermissionEffect::Deny,
        ),
        (PermissionAction::READ, "id_*", PermissionEffect::Deny),
        (PermissionAction::READ, "*/id_*", PermissionEffect::Deny),
        (PermissionAction::READ, ".netrc", PermissionEffect::Deny),
        (PermissionAction::READ, "*/.netrc", PermissionEffect::Deny),
        (
            PermissionAction::READ,
            "application_default_credentials.json",
            PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "*/application_default_credentials.json",
            PermissionEffect::Deny,
        ),
    ];
    let mut permissions = IndexMap::new();
    for (action, resource, effect) in definitions {
        let entry = permissions
            .entry(action.into())
            .or_insert_with(|| PermissionValue::Resources(IndexMap::new()));
        let PermissionValue::Resources(resources) = entry else {
            unreachable!("synthetic permissions use map form")
        };
        resources.insert(
            cookie_agent_identity::WildcardPattern::new(resource)
                .map_err(|_| EngineError::RuntimeCompileFailed)?,
            effect,
        );
    }
    Ok(permissions)
}

#[cfg(any(test, feature = "test-support"))]
fn first_available_selection(models: &CompiledModelRuntime) -> Option<ModelSelection> {
    models.models().values().find_map(|model| {
        (model.model.status == CompiledModelStatus::Available).then(|| ModelSelection {
            model: model.key.clone(),
            variant: model.model.default_variant.clone(),
        })
    })
}

/// The agents `owner`'s `permissions` let it delegate to: every eligible
/// agent a non-deny `delegate` rule names or matches. `${agent_id}` names
/// `owner` itself, so a template shared by several agents (`_acp`) lets each
/// delegate to another session of its own.
pub(crate) fn delegation_targets(
    owner: &AgentId,
    permissions: &IndexMap<cookie_agent_config::PermissionKey, PermissionValue>,
    known_agents: &BTreeMap<AgentId, ResolvedAgent>,
) -> Vec<AgentId> {
    let eligible_matches = |pattern: &str| -> Vec<AgentId> {
        known_agents
            .iter()
            .filter(move |(id, agent)| {
                // Only eligible subagents become targets; runtime
                // spawn enforces the same eligibility again.
                agent.document.frontmatter.enabled
                    && matches!(
                        agent.document.frontmatter.mode,
                        cookie_agent_protocol::AgentMode::Subagent
                            | cookie_agent_protocol::AgentMode::All
                    )
                    && cookie_agent_config::simple_wildcard_match(pattern, id.as_str())
            })
            .map(|(id, _)| id.clone())
            .collect()
    };
    let mut targets = Vec::new();
    match permissions.get(&cookie_agent_config::PermissionKey::any(
        PermissionAction::SUBAGENT,
    )) {
        // Scalar effects are documented as equivalent to a `"*"` mapping:
        // expand them over every eligible subagent like any wildcard rule.
        Some(PermissionValue::Effect(effect)) if *effect != PermissionEffect::Deny => {
            targets.extend(eligible_matches("*"));
        }
        Some(PermissionValue::Resources(resources)) => {
            for (resource, effect) in resources {
                if *effect == PermissionEffect::Deny {
                    continue;
                }
                let [own_id, ..] = cookie_agent_identity::WildcardPattern::MEMORY_VARIABLES;
                let pattern = if resource.as_str() == own_id {
                    owner.as_str()
                } else {
                    resource.as_str()
                };
                if pattern.contains('*') || pattern.contains('?') {
                    // Wildcard delegation uses the same matching as every
                    // other permission: expand against the known agent set.
                    targets.extend(eligible_matches(pattern));
                } else if let Ok(target) = AgentId::new(pattern)
                    && known_agents.contains_key(&target)
                {
                    // A name no agent has yet (an ACP agent whose runtime
                    // has not reported it) becomes a target once one does;
                    // until then it is a configuration diagnostic.
                    targets.push(target);
                }
            }
        }
        _ => {}
    }
    targets.sort();
    targets.dedup();
    targets
}

pub(crate) fn selection_available(
    models: &CompiledModelRuntime,
    selection: &ModelSelection,
) -> bool {
    models.model(&selection.model).is_some_and(|model| {
        model.model.status == CompiledModelStatus::Available
            && selection
                .variant
                .as_ref()
                .is_none_or(|variant| model.model.variants.contains_key(variant))
    })
}

#[cfg(test)]
mod tests {
    use cookie_agent_config::{PermissionAction, PermissionEffect, PermissionValue};
    use cookie_agent_identity::WildcardPattern;
    use indexmap::IndexMap;

    use std::collections::BTreeMap;

    use super::{ResolvedAgent, built_in_internal_documents, delegation_targets, fingerprint};
    use cookie_agent_config::{
        AgentDocument, AgentDocumentSource, AgentFrontmatter, AgentLimits, AgentMode,
        AgentModelFallback, AgentModelRef, BUILT_IN_APPROVAL_AGENT_ID,
        BUILT_IN_COMPACTION_AGENT_ID, BUILT_IN_TITLE_AGENT_ID,
    };
    use cookie_agent_identity::AgentId as IdentityAgentId;

    /// The agent whose rules a test reads; none of them names `${agent_id}`.
    fn test_owner() -> IdentityAgentId {
        IdentityAgentId::new("primary").unwrap()
    }

    #[test]
    fn delegation_targets_require_named_non_deny_permissions() {
        let known = BTreeMap::new();
        assert!(delegation_targets(&test_owner(), &IndexMap::new(), &known).is_empty());

        let mut resources = IndexMap::new();
        resources.insert(WildcardPattern::new("*").unwrap(), PermissionEffect::Deny);
        resources.insert(
            WildcardPattern::new("reviewer").unwrap(),
            PermissionEffect::Ask,
        );
        let permissions = IndexMap::from([(
            cookie_agent_config::PermissionKey::any(PermissionAction::SUBAGENT),
            PermissionValue::Resources(resources),
        )]);
        // A named target is one only once an agent has the name.
        assert!(delegation_targets(&test_owner(), &permissions, &known).is_empty());
        let reviewer = cookie_agent_protocol::AgentId::new("reviewer").unwrap();
        let known = BTreeMap::from([(
            reviewer.clone(),
            ResolvedAgent {
                document: built_in_internal_documents()
                    .expect("built-in internal documents")
                    .into_values()
                    .next()
                    .expect("a document"),
                resolved_fallback: Vec::new(),
                unset_models: Vec::new(),
                runnable_as_root: false,
                acp: None,
                unavailable: None,
            },
        )]);
        assert_eq!(
            delegation_targets(&test_owner(), &permissions, &known),
            [reviewer]
        );
    }

    #[test]
    fn built_in_agents_ship_without_message_rules() {
        for document in built_in_internal_documents()
            .expect("built-in internal documents")
            .values()
        {
            assert!(
                document
                    .frontmatter
                    .permissions
                    .get(&PermissionAction::MESSAGE)
                    .is_none(),
                "internal agent `{}` must not grant message authority",
                document.id
            );
        }
    }

    #[test]
    fn built_in_and_authored_internal_documents_declare_no_output_cap() {
        let authored: AgentFrontmatter = serde_json::from_value(serde_json::json!({
            "description": "Authored internal",
            "mode": "internal",
            "enabled": true,
            "models": [{ "model": "${parent_model}" }]
        }))
        .expect("authored internal frontmatter");
        // Zero means "inherit the owner run's cap", not "unbounded".
        assert_eq!(authored.limits.max_output_tokens, 0);

        let documents = built_in_internal_documents().expect("built-in internal documents");
        assert_eq!(documents.len(), 3);
        for document in documents.values() {
            assert_eq!(
                document.frontmatter.limits.max_output_tokens, 0,
                "built-in internal agent `{}` must inherit the owner run's output cap",
                document.id
            );
        }

        let explicit: AgentFrontmatter = serde_json::from_value(serde_json::json!({
            "description": "Authored internal",
            "mode": "internal",
            "enabled": true,
            "models": [{ "model": "${parent_model}" }],
            "limits": { "max_output_tokens": 64 }
        }))
        .expect("authored internal frontmatter");
        assert_eq!(explicit.limits.max_output_tokens, 64);
    }

    #[test]
    fn compaction_keeps_its_prompt_as_a_fallback() {
        // Approval and titles come from the official agents (test builds
        // add them); only compaction keeps a document daemons fall back to.
        let documents = built_in_internal_documents().expect("built-in internal documents");
        let compaction = &documents[&IdentityAgentId::new(BUILT_IN_COMPACTION_AGENT_ID).unwrap()];
        assert_eq!(compaction.body, "{{default_prompt}}\n");
        assert!(documents.contains_key(&IdentityAgentId::new(BUILT_IN_APPROVAL_AGENT_ID).unwrap()));
        assert!(documents.contains_key(&IdentityAgentId::new(BUILT_IN_TITLE_AGENT_ID).unwrap()));
    }

    fn test_agent(id: &str, mode: AgentMode, enabled: bool) -> ResolvedAgent {
        let id = IdentityAgentId::new(id).expect("agent ID");
        let body = "Test agent.\n".to_owned();
        let frontmatter = AgentFrontmatter {
            exposure: Default::default(),
            description: "Test agent".to_owned(),
            mode,
            enabled,
            models: vec![AgentModelFallback {
                model: AgentModelRef::ParentModel,
                variant: None,
                cache: None,
            }],
            limits: AgentLimits {
                timeout_ms: 0,
                max_output_tokens: 1_024,
            },
            permissions: IndexMap::new(),
            agent_md: None,
            acp: None,
        };
        let document_fingerprint = fingerprint(
            "cookie-agent/test-agent-document/v1",
            &(id.as_str(), &frontmatter, &body),
        )
        .expect("fingerprint");
        let prompt_fingerprint =
            fingerprint("cookie-agent/system-prompt/v1", &body).expect("fingerprint");
        ResolvedAgent {
            document: AgentDocument {
                official: false,
                official_version: None,
                id,
                frontmatter,
                body,
                source: AgentDocumentSource::BuiltIn,
                document_fingerprint,
                prompt_fingerprint,
            },
            resolved_fallback: Vec::new(),
            unset_models: Vec::new(),
            runnable_as_root: false,
            acp: None,
            unavailable: None,
        }
    }

    #[test]
    fn wildcard_delegation_expands_to_matching_eligible_subagents() {
        let mut known = BTreeMap::new();
        for (id, mode, enabled) in [
            ("sub-worker", AgentMode::Subagent, true),
            ("sub-disabled", AgentMode::Subagent, false),
            ("sub-primary", AgentMode::Primary, true),
            ("explore", AgentMode::Subagent, true),
        ] {
            let agent = test_agent(id, mode, enabled);
            known.insert(agent.document.id.clone(), agent);
        }
        let mut resources = IndexMap::new();
        resources.insert(
            WildcardPattern::new("sub-*").unwrap(),
            PermissionEffect::Allow,
        );
        resources.insert(
            WildcardPattern::new("explore").unwrap(),
            PermissionEffect::Allow,
        );
        let permissions = IndexMap::from([(
            cookie_agent_config::PermissionKey::any(PermissionAction::SUBAGENT),
            PermissionValue::Resources(resources),
        )]);
        // Disabled and non-subagent matches are excluded; concrete and
        // wildcard targets merge and dedupe.
        assert_eq!(
            delegation_targets(&test_owner(), &permissions, &known),
            [
                cookie_agent_protocol::AgentId::new("explore").unwrap(),
                cookie_agent_protocol::AgentId::new("sub-worker").unwrap(),
            ]
        );

        // A scalar `delegate: allow` is equivalent to a `"*"` mapping and
        // expands over every eligible subagent.
        let scalar = IndexMap::from([(
            cookie_agent_config::PermissionKey::any(PermissionAction::SUBAGENT),
            PermissionValue::Effect(PermissionEffect::Allow),
        )]);
        assert_eq!(
            delegation_targets(&test_owner(), &scalar, &known),
            [
                cookie_agent_protocol::AgentId::new("explore").unwrap(),
                cookie_agent_protocol::AgentId::new("sub-worker").unwrap(),
            ]
        );
        let scalar_deny = IndexMap::from([(
            cookie_agent_config::PermissionKey::any(PermissionAction::SUBAGENT),
            PermissionValue::Effect(PermissionEffect::Deny),
        )]);
        assert!(delegation_targets(&test_owner(), &scalar_deny, &known).is_empty());
    }
}
