//! Deferred tools (`docs/site/specs/deferred-tools-cookie.md`): which tools a
//! request defers, the tool round its eager tools come from, and the
//! announcements that tell the model what it can load.
//!
//! Deferral is generic: [`policy_defers`] alone decides which composed tools
//! are deferred. Everything else here asks only whether a tool is deferred.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashSet},
};

use cookie_agent_config::{DEFERRED_BUILTIN_GROUPS, DeferredToolsConfig};
use cookie_agent_protocol::{
    AnnouncedToolGroup, EventPayload, RoundToolDefinition, RoundToolSource, ToolGroupSource,
};
use cookie_agent_runtime_api::ProvidedToolSource;
use oven_sdk::{JsonSchema, ToolDefinition};

use crate::events::{DeferralFold, ToolRound};
use crate::runtimes::SourcedProvider;

pub(crate) mod record;

/// The loader tool: finds deferred tools, and loads them where the model
/// can.
pub(crate) const TOOL_SEARCH: &str = "tool_search";
/// Runs a deferred tool by name where nothing can load one (tools on
/// demand, `docs/site/specs/acp-tools-on-demand.md`).
pub(crate) const TOOL_CALL: &str = "tool_call";
/// The retired loader that loaded deferred tools by name; history written
/// before `tool_search` loaded holds its calls.
pub(crate) const LEGACY_TOOL_LOAD: &str = "tool_load";

/// Whether `name` is one of the tools that stand in for deferred ones, the
/// retired loader included.
pub(crate) fn is_loader(name: &str) -> bool {
    matches!(name, TOOL_SEARCH | TOOL_CALL | LEGACY_TOOL_LOAD)
}

/// Drops from `request`'s stored tool loads every name the request does not
/// declare: a tool renamed or removed since the session loaded it. Oven would
/// warn about each such name on every request; the tool left the round, as a
/// tool whose provider is gone does, and `tool_search` finds it again.
pub(crate) fn drop_undeclared_loads(request: &mut oven_sdk::Request) {
    let declared: BTreeSet<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for turn in &mut request.history {
        let oven_sdk::HistoryTurn::Tool(message) = turn else {
            continue;
        };
        for result in &mut message.results {
            if let oven_sdk::ToolContent::LoadTools { names, .. } = &mut result.content {
                names.retain(|name| declared.contains(name.as_str()));
            }
        }
    }
}

/// Whether the calls of `name` only load tools, so their results say
/// nothing once the tools are folded.
pub(crate) fn loads_tools(name: &str) -> bool {
    matches!(name, TOOL_SEARCH | LEGACY_TOOL_LOAD)
}

/// How a request offers the tools the policy defers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeferralMode {
    /// Nothing is deferred: every tool is declared (an ACP agent whose
    /// harness searches its own tools, or no loader tool to stand in).
    Off,
    /// The model loads deferred tools: they are declared deferred, and
    /// `tool_search` loads them.
    Load,
    /// Nothing loads them: they are left out of the request, `tool_search`
    /// gives their definitions, and `tool_call` runs them.
    Call,
}

/// The deferral policy: whether a composed tool is deferred on a model that
/// defers. A group's `on` or `deferred` choice (`forced`, session tool
/// groups spec section 5.1) decides first; otherwise it picks MCP and plugin
/// tools (section 4), and the tools of the built-in groups in
/// [`DEFERRED_BUILTIN_GROUPS`] (stable prefix spec, section 3), unless
/// `config` sends their group up front.
pub(crate) fn policy_defers(
    source: &SourcedProvider,
    tool: &str,
    config: &DeferredToolsConfig,
    forced: Option<cookie_agent_protocol::ToolGroupState>,
) -> bool {
    match forced {
        Some(cookie_agent_protocol::ToolGroupState::On) => return false,
        Some(cookie_agent_protocol::ToolGroupState::Deferred) => return true,
        Some(cookie_agent_protocol::ToolGroupState::Off) | None => {}
    }
    match source.provider.tool_source(tool) {
        Some(ProvidedToolSource::Mcp { .. } | ProvidedToolSource::Plugin { .. }) => {
            !source.provider.always_load(tool)
        }
        None => source.provider.tool_group(tool).is_some_and(|group| {
            group.deferred
                || (DEFERRED_BUILTIN_GROUPS.contains(&group.name.as_ref())
                    && !config.always_loads(&group.name))
        }),
    }
}

/// The group a tool is announced under (section 7.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Group {
    pub(crate) name: String,
    pub(crate) source: ToolGroupSource,
    pub(crate) summary: Option<String>,
}

pub(crate) fn group_of(source: &SourcedProvider, tool: &str) -> Group {
    match source.provider.tool_source(tool) {
        Some(ProvidedToolSource::Mcp { server }) => Group {
            name: server,
            source: ToolGroupSource::Mcp,
            summary: source.provider.source_summary(tool),
        },
        Some(ProvidedToolSource::Plugin { plugin }) => Group {
            name: plugin,
            source: ToolGroupSource::Plugin,
            summary: source.provider.source_summary(tool),
        },
        None => match source.provider.tool_group(tool) {
            Some(group) => Group {
                name: group.name.into_owned(),
                source: ToolGroupSource::Builtin,
                summary: Some(group.summary.into_owned()),
            },
            // A runtime's tool that names no group belongs to its
            // capability's (session tool groups spec, section 4.1).
            None => Group {
                name: match (&source.attachment, source.origin.runtime()) {
                    (Some(_), Some(runtime)) => runtime.capability().as_str().to_owned(),
                    (Some(attachment), None) => attachment.to_string(),
                    (None, _) => {
                        let id = source.provider.provider_id();
                        id.strip_prefix("builtin.").unwrap_or(id).to_owned()
                    }
                },
                source: ToolGroupSource::Builtin,
                summary: None,
            },
        },
    }
}

/// A tool provider as prompt sections know it: its ID and the attachment
/// that offers it.
pub(crate) type ProviderKey = (String, Option<String>);

/// How a round records a provider in `prompt_groups`.
pub(crate) fn provider_label((id, attachment): &ProviderKey) -> String {
    attachment
        .as_ref()
        .map_or_else(|| id.clone(), |attachment| format!("{id}@{attachment}"))
}

/// The providers whose prompt sections leave the system prompt: each has a
/// tool, and none of its tools is eager (section 7.3).
pub(crate) fn deferred_providers<'a>(
    tools: impl IntoIterator<Item = (&'a str, &'a ProviderKey)>,
    eager: &BTreeSet<String>,
) -> BTreeSet<ProviderKey> {
    let mut providers = BTreeMap::<&ProviderKey, bool>::new();
    for (name, provider) in tools {
        *providers.entry(provider).or_default() |= eager.contains(name);
    }
    providers
        .into_iter()
        .filter(|(_, has_eager)| !has_eager)
        .map(|(provider, _)| provider.clone())
        .collect()
}

/// One composed tool as the plan sees it.
pub(crate) struct Candidate {
    pub(crate) definition: ToolDefinition,
    pub(crate) group: Group,
    pub(crate) provider: ProviderKey,
    /// The policy defers it.
    pub(crate) deferred: bool,
    /// Where a runtime tool comes from, recorded with the round.
    pub(crate) source: Option<RoundToolSource>,
    /// The machines a routed tool is offered on, recorded with the round.
    pub(crate) machines: Vec<String>,
}

/// A composed tool on a model that does not defer.
pub(crate) struct EagerCandidate {
    pub(crate) definition: ToolDefinition,
    pub(crate) provider: ProviderKey,
    pub(crate) source: Option<RoundToolSource>,
    pub(crate) group: Group,
    /// The machines a routed tool is offered on, recorded with the round.
    pub(crate) machines: Vec<String>,
}

/// A deferred tool of a request, as the loader tools read it.
#[derive(Clone, Debug)]
pub(crate) struct DeferredEntry {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) parameters: serde_json::Value,
    pub(crate) group: Group,
    pub(crate) provider: ProviderKey,
}

/// What the loader tools of a session see: the deferred and eager tools of
/// its latest request, and the tools its results loaded.
#[derive(Clone, Debug, Default)]
pub(crate) struct DeferralView {
    /// Shared with the view of the request before, while an entry stays
    /// the same.
    pub(crate) deferred: Vec<std::sync::Arc<DeferredEntry>>,
    pub(crate) eager: BTreeSet<String>,
    pub(crate) loaded: BTreeSet<String>,
    /// The rendered prompt sections of each deferred provider the model has
    /// not had them of; the first load of one of its tools carries them,
    /// or where nothing loads, the first `tool_search` result that
    /// describes one.
    pub(crate) sections: BTreeMap<ProviderKey, String>,
    /// Nothing loads the deferred tools: `tool_search` gives definitions
    /// and `tool_call` runs them.
    pub(crate) via_call: bool,
}

/// A request's tools under deferral.
pub(crate) struct DeferralPlan {
    /// Every tool the request declares, sorted by name.
    pub(crate) definitions: Vec<ToolDefinition>,
    /// Round tools that left the session but stay declared until the round
    /// ends; a call to one is refused.
    pub(crate) departed: HashSet<String>,
    /// Records to append before the request: a round start, an announcement.
    pub(crate) pending: Vec<EventPayload>,
    pub(crate) view: DeferralView,
    /// Providers whose prompt sections leave the system prompt.
    pub(crate) deferred_providers: BTreeSet<ProviderKey>,
}

/// How the live tools moved from a round's record, by name (frozen context
/// spec, section 6.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RoundDrift {
    /// Round tools whose live parameter schema differs from the record's.
    pub(crate) changed: Vec<String>,
    /// Live tools the round does not declare; counted only on a model that
    /// cannot defer them.
    pub(crate) added: Vec<String>,
    /// Live tools the round does not declare, whether or not they call for a
    /// refresh: what a refresh's record names as added, since the round it
    /// starts offers them.
    pub(crate) joined: Vec<String>,
    /// Round tools no longer live.
    pub(crate) removed: Vec<String>,
}

impl RoundDrift {
    /// Whether the drift calls for a refresh: a changed parameter schema, or
    /// a tool joined that the model could not load deferred.
    pub(crate) fn refreshes(&self) -> bool {
        !self.changed.is_empty() || !self.added.is_empty()
    }
}

/// The drift of `live` from `round`; `joins` says whether a tool the round
/// lacks counts (a model that does not defer). A changed description alone
/// is no drift: the round's stays until its end.
pub(crate) fn round_drift<'a>(
    round: Option<&ToolRound>,
    live: impl IntoIterator<Item = &'a ToolDefinition>,
    joins: bool,
) -> RoundDrift {
    let Some(round) = round else {
        return RoundDrift::default();
    };
    let live = live
        .into_iter()
        .map(|definition| (definition.name.as_str(), definition))
        .collect::<std::collections::HashMap<_, _>>();
    let mut drift = RoundDrift::default();
    for tool in &round.tools {
        match live.get(tool.name.as_str()) {
            Some(definition) if definition.input_schema.as_value() != &tool.parameters => {
                drift.changed.push(tool.name.clone());
            }
            Some(_) => {}
            None if !is_loader(&tool.name) => drift.removed.push(tool.name.clone()),
            None => {}
        }
    }
    let declared = round
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<HashSet<_>>();
    drift.joined = live
        .keys()
        .filter(|name| !declared.contains(*name) && !is_loader(name))
        .map(|name| (*name).to_owned())
        .collect();
    drift.joined.sort();
    if joins {
        drift.added.clone_from(&drift.joined);
    }
    drift
}

fn round_definition(
    definition: &ToolDefinition,
    source: Option<&RoundToolSource>,
    group: Option<&Group>,
    machines: &[String],
) -> RoundToolDefinition {
    RoundToolDefinition {
        name: definition.name.clone(),
        description: definition.description.clone(),
        parameters: definition.input_schema.as_value().clone(),
        provider_options: definition.provider_options.clone(),
        source: source.cloned(),
        group: group.map(|group| cookie_agent_protocol::RoundToolGroup {
            name: group.name.clone(),
            source: group.source,
        }),
        machines: machines.to_vec(),
    }
}

fn declared(definition: &RoundToolDefinition) -> Option<ToolDefinition> {
    let mut declared = ToolDefinition::new(
        definition.name.clone(),
        definition.description.clone(),
        JsonSchema::new(definition.parameters.clone()).ok()?,
    );
    declared.provider_options = definition.provider_options.clone();
    Some(declared)
}

/// [`plan_reusing`] with no request before, on a model that loads.
#[cfg(test)]
pub(crate) fn plan(
    candidates: Vec<Candidate>,
    loaders: &[ToolDefinition],
    fold: &DeferralFold,
) -> DeferralPlan {
    plan_reusing(
        candidates,
        loaders,
        fold,
        &DeferralView::default(),
        DeferralMode::Load,
        false,
    )
}

/// Plans a request's tools under deferral (sections 4, 7 and 8), `mode`
/// saying whether the model loads deferred tools or they run through
/// `tool_call` (tools on demand).
///
/// `candidates` are the composed tools, the loader tools excluded;
/// `loaders` are the loader tools' definitions. The tool round comes from
/// `fold`, or starts here when the log has none since its checkpoint, with
/// the loader tools when a tool is deferred or `keep_loaders`. The view
/// takes each deferred tool's entry from `previous`, the view of the
/// request before, while the tool is unchanged: a step copies no
/// description or schema of a tool that stayed deferred.
pub(crate) fn plan_reusing(
    mut candidates: Vec<Candidate>,
    loaders: &[ToolDefinition],
    fold: &DeferralFold,
    previous: &DeferralView,
    mode: DeferralMode,
    keep_loaders: bool,
) -> DeferralPlan {
    let via_call = mode == DeferralMode::Call;
    let mut pending = Vec::new();
    // The round's record is borrowed, not copied, unless it changes here.
    let mut round: Cow<'_, [RoundToolDefinition]> = match &fold.round {
        Some(round) => Cow::Borrowed(&round.tools),
        None => {
            // A round after a checkpoint declares the tools it folded; where
            // nothing loads, one declares what an earlier model loaded.
            for candidate in candidates.iter_mut() {
                let name = &candidate.definition.name;
                let declared =
                    fold.folded.contains(name) || (via_call && fold.loaded.contains(name));
                candidate.deferred &= !declared;
            }
            let mut tools = candidates
                .iter()
                .filter(|candidate| !candidate.deferred)
                .map(|candidate| {
                    round_definition(
                        &candidate.definition,
                        candidate.source.as_ref(),
                        Some(&candidate.group),
                        &candidate.machines,
                    )
                })
                .collect::<Vec<_>>();
            if keep_loaders || candidates.iter().any(|candidate| candidate.deferred) {
                tools.extend(
                    loaders
                        .iter()
                        .map(|loader| round_definition(loader, None, None, &[])),
                );
            }
            tools.sort_by(|left, right| left.name.cmp(&right.name));
            let mut prompt_groups = candidates
                .iter()
                .filter(|candidate| !candidate.deferred)
                .map(|candidate| provider_label(&candidate.provider))
                .collect::<Vec<_>>();
            prompt_groups.sort();
            prompt_groups.dedup();
            pending.push(EventPayload::ToolRoundStarted {
                tools: tools.clone(),
                prompt_groups,
                engine_build: crate::release::build_id(),
            });
            Cow::Owned(tools)
        }
    };
    let eager_names = round
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<BTreeSet<_>>();
    let all_present = candidates
        .iter()
        .map(|candidate| candidate.definition.name.clone())
        .collect::<HashSet<_>>();
    let present = all_present.clone();
    let deferred_providers = deferred_providers(
        candidates
            .iter()
            .map(|candidate| (candidate.definition.name.as_str(), &candidate.provider)),
        &eager_names,
    );
    let present = if via_call {
        present
    } else {
        // Where tools load, one that left the deferred set is told as gone.
        HashSet::new()
    };
    // A tool not in the round is deferred: the policy defers it, or it
    // arrived mid-round (section 8.2). Where nothing loads, one an earlier
    // model loaded is declared all the same, since the history calls it.
    let (promoted, deferred): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .filter(|candidate| !eager_names.contains(&candidate.definition.name))
        .partition(|candidate| via_call && fold.loaded.contains(&candidate.definition.name));
    if fold.round.is_some()
        && !deferred.is_empty()
        && !loaders.is_empty()
        && !eager_names.contains(TOOL_SEARCH)
    {
        // The loader tool joins mid-round, once.
        let tools = round.to_mut();
        tools.extend(
            loaders
                .iter()
                .map(|loader| round_definition(loader, None, None, &[])),
        );
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        pending.push(EventPayload::ToolRoundStarted {
            tools: round.to_vec(),
            prompt_groups: fold
                .round
                .as_ref()
                .map(|round| round.prompt_groups.clone())
                .unwrap_or_default(),
            // The same round, so the same build.
            engine_build: fold
                .round
                .as_ref()
                .and_then(|round| round.engine_build.clone()),
        });
    }
    let mut definitions = Vec::with_capacity(round.len() + promoted.len() + deferred.len());
    let mut departed = HashSet::new();
    let mut eager = BTreeSet::new();
    // The stand-ins a round declares keep its record's descriptions, unless
    // the model now reaches deferred tools another way than when the round
    // started: then the request's own stand in.
    let recorded_stand_ins = round
        .iter()
        .map(|tool| tool.name.as_str())
        .filter(|name| matches!(*name, TOOL_SEARCH | TOOL_CALL))
        .collect::<BTreeSet<_>>();
    let live_stand_ins = loaders
        .iter()
        .map(|loader| loader.name.as_str())
        .collect::<BTreeSet<_>>();
    let replace_stand_ins = !recorded_stand_ins.is_empty() && recorded_stand_ins != live_stand_ins;
    for tool in round.iter() {
        if replace_stand_ins && matches!(tool.name.as_str(), TOOL_SEARCH | TOOL_CALL) {
            continue;
        }
        if let Some(definition) = declared(tool) {
            eager.insert(tool.name.clone());
            definitions.push(definition);
        }
        if !all_present.contains(&tool.name) && !is_loader(&tool.name) {
            departed.insert(tool.name.clone());
        }
    }
    if replace_stand_ins {
        for loader in loaders {
            eager.insert(loader.name.clone());
            definitions.push(loader.clone());
        }
    }
    for candidate in promoted {
        eager.insert(candidate.definition.name.clone());
        definitions.push(candidate.definition);
    }
    let previous = previous
        .deferred
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect::<std::collections::HashMap<_, _>>();
    let mut entries = Vec::with_capacity(deferred.len());
    for candidate in deferred {
        let definition = &candidate.definition;
        let reused = previous
            .get(definition.name.as_str())
            .filter(|entry| {
                entry.description == definition.description
                    && entry.parameters == *definition.input_schema.as_value()
                    && entry.group == candidate.group
                    && entry.provider == candidate.provider
            })
            .map(|entry| std::sync::Arc::clone(entry));
        entries.push(reused.unwrap_or_else(|| {
            std::sync::Arc::new(DeferredEntry {
                name: definition.name.clone(),
                description: definition.description.clone(),
                parameters: definition.input_schema.as_value().clone(),
                group: candidate.group,
                provider: candidate.provider,
            })
        }));
        // Where nothing loads, a deferred tool is not declared at all.
        if !via_call {
            definitions.push(candidate.definition.deferred());
        }
    }
    definitions.sort_by(|left, right| left.name.cmp(&right.name));
    if let Some(announcement) = announcement(&entries, fold, via_call, &present) {
        pending.push(announcement);
    }
    DeferralPlan {
        definitions,
        departed,
        pending,
        view: DeferralView {
            deferred: entries,
            eager,
            loaded: fold.loaded.clone(),
            sections: BTreeMap::new(),
            via_call,
        },
        deferred_providers,
    }
}

/// A request's tools on a model that does not defer: every tool up front.
pub(crate) struct EagerPlan {
    /// Every tool the request declares, sorted by name.
    pub(crate) definitions: Vec<ToolDefinition>,
    /// Round tools that left the session but stay declared until the round
    /// ends; a call to one is refused.
    pub(crate) departed: HashSet<String>,
    /// The round start to append before the request, if one starts.
    pub(crate) pending: Vec<EventPayload>,
}

/// Plans a request's tools on a model that does not defer (stable prefix
/// spec, section 4). The round's tools are declared from its record, those
/// that left included; a tool that joined is declared from its live
/// definition. A round starts here when the log has none since its
/// checkpoint, with every composed tool. A loader tool a deferring model's
/// round declared is left out: nothing is loadable here.
pub(crate) fn plan_eager(candidates: Vec<EagerCandidate>, fold: &DeferralFold) -> EagerPlan {
    let mut pending = Vec::new();
    // The round's record is borrowed, not copied.
    let round: Cow<'_, [RoundToolDefinition]> = match &fold.round {
        Some(round) => Cow::Borrowed(&round.tools),
        None => {
            let mut tools = candidates
                .iter()
                .map(|candidate| {
                    round_definition(
                        &candidate.definition,
                        candidate.source.as_ref(),
                        Some(&candidate.group),
                        &candidate.machines,
                    )
                })
                .collect::<Vec<_>>();
            tools.sort_by(|left, right| left.name.cmp(&right.name));
            let mut prompt_groups = candidates
                .iter()
                .map(|candidate| provider_label(&candidate.provider))
                .collect::<Vec<_>>();
            prompt_groups.sort();
            prompt_groups.dedup();
            pending.push(EventPayload::ToolRoundStarted {
                tools: tools.clone(),
                prompt_groups,
                engine_build: crate::release::build_id(),
            });
            Cow::Owned(tools)
        }
    };
    let present = candidates
        .iter()
        .map(|candidate| candidate.definition.name.clone())
        .collect::<HashSet<_>>();
    let mut in_round = HashSet::with_capacity(round.len());
    let mut definitions = Vec::with_capacity(round.len() + candidates.len());
    let mut departed = HashSet::new();
    for tool in round.iter() {
        in_round.insert(tool.name.clone());
        if is_loader(&tool.name) {
            continue;
        }
        if let Some(definition) = declared(tool) {
            definitions.push(definition);
        }
        if !present.contains(&tool.name) {
            departed.insert(tool.name.clone());
        }
    }
    definitions.extend(
        candidates
            .into_iter()
            .filter(|candidate| !in_round.contains(&candidate.definition.name))
            .map(|candidate| candidate.definition),
    );
    definitions.sort_by(|left, right| left.name.cmp(&right.name));
    EagerPlan {
        definitions,
        departed,
        pending,
    }
}

/// The announcement of what became loadable and what left since the
/// announcements `fold` adds up to; `None` when nothing changed (section 7.2).
/// A tool of `present` has not left. A change of how deferred tools are
/// reached (`via_call`) tells every group again, in the new wording.
pub(crate) fn announcement(
    entries: &[std::sync::Arc<DeferredEntry>],
    fold: &DeferralFold,
    via_call: bool,
    present: &HashSet<String>,
) -> Option<EventPayload> {
    let reworded = fold
        .announced_via_tool_call
        .is_some_and(|before| before != via_call);
    let mut loadable = BTreeMap::<&str, (&Group, BTreeSet<&str>)>::new();
    for entry in entries {
        if !fold.loaded.contains(&entry.name) {
            loadable
                .entry(entry.group.name.as_str())
                .or_insert_with(|| (&entry.group, BTreeSet::new()))
                .1
                .insert(entry.name.as_str());
        }
    }
    let declared = entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<HashSet<_>>();
    let mut added = Vec::new();
    for (name, (group, tools)) in &loadable {
        let known = fold.announced.get(*name).filter(|_| !reworded);
        let new = tools
            .iter()
            .filter(|tool| known.is_none_or(|state| !state.tools.contains(**tool)))
            .map(|tool| (*tool).to_owned())
            .collect::<Vec<_>>();
        if new.is_empty() {
            continue;
        }
        let summary = group
            .summary
            .clone()
            .filter(|summary| known.is_none_or(|state| state.summary.as_ref() != Some(summary)))
            .map(|summary| bounded_summary(&summary));
        added.push(AnnouncedToolGroup {
            name: (*name).to_owned(),
            source: group.source,
            summary,
            untrusted: false,
            tools: new,
        });
    }
    // A loaded tool stays declared, so only a tool that left the request
    // altogether is removed.
    let mut removed = Vec::new();
    for (name, state) in &fold.announced {
        let gone = state
            .tools
            .iter()
            .filter(|tool| !declared.contains(tool.as_str()) && !present.contains(*tool))
            .cloned()
            .collect::<Vec<_>>();
        if !gone.is_empty() {
            removed.push(AnnouncedToolGroup {
                name: name.clone(),
                source: entries
                    .iter()
                    .find(|entry| &entry.group.name == name)
                    .map_or(ToolGroupSource::Unknown, |entry| entry.group.source),
                summary: None,
                untrusted: false,
                tools: gone,
            });
        }
    }
    (!added.is_empty() || !removed.is_empty()).then_some(EventPayload::DeferredToolsAnnounced {
        added,
        removed,
        via_tool_call: via_call,
    })
}

/// The notice of the round's tools that left since the notices `fold` adds
/// up to, on one machine or everywhere, and of those that came back while
/// still declared (session tool groups spec, section 8.2); `None` when
/// nothing changed or no round is under way. `current` maps each tool the
/// request publishes to the machines a routed one is offered on now.
pub(crate) fn availability_announcement(
    current: &std::collections::HashMap<String, Vec<String>>,
    fold: &DeferralFold,
) -> Option<EventPayload> {
    use cookie_agent_protocol::UnavailableToolGroup;
    let round = fold.round.as_ref()?;
    let mut gone = BTreeSet::<(String, Option<String>)>::new();
    for tool in &round.tools {
        if is_loader(&tool.name) {
            continue;
        }
        match current.get(&tool.name) {
            None => {
                gone.insert((tool.name.clone(), None));
            }
            Some(machines) => {
                for machine in tool
                    .machines
                    .iter()
                    .filter(|machine| !machines.contains(machine))
                {
                    gone.insert((tool.name.clone(), Some(machine.clone())));
                }
            }
        }
    }
    let groups = |keys: Vec<&(String, Option<String>)>, with_places: bool| {
        let mut grouped = BTreeMap::<
            (Option<String>, String),
            (ToolGroupSource, Vec<String>, BTreeSet<String>),
        >::new();
        for (tool, machine) in keys {
            let declared = round.tools.iter().find(|declared| &declared.name == tool);
            let (name, source) = declared
                .and_then(|declared| declared.group.as_ref())
                .map_or((tool.clone(), ToolGroupSource::Builtin), |group| {
                    (group.name.clone(), group.source)
                });
            let entry = grouped
                .entry((machine.clone(), name))
                .or_insert_with(|| (source, Vec::new(), BTreeSet::new()));
            entry.1.push(tool.clone());
            if with_places && machine.is_some() {
                entry
                    .2
                    .extend(current.get(tool).into_iter().flatten().cloned());
            }
        }
        grouped
            .into_iter()
            .map(
                |((machine, name), (source, tools, places))| UnavailableToolGroup {
                    name,
                    source,
                    machine,
                    available_on: places.into_iter().collect(),
                    tools,
                },
            )
            .collect::<Vec<_>>()
    };
    let unavailable = groups(gone.difference(&fold.unavailable).collect(), true);
    let available_again = groups(fold.unavailable.difference(&gone).collect(), false);
    (!unavailable.is_empty() || !available_again.is_empty()).then_some(
        EventPayload::ToolsAvailabilityAnnounced {
            unavailable,
            available_again,
        },
    )
}

/// A summary within its byte bound, cut at a character boundary.
fn bounded_summary(summary: &str) -> String {
    const MARKER: &str = " [truncated]";
    let limit = AnnouncedToolGroup::MAX_SUMMARY_BYTES;
    if summary.len() <= limit {
        return summary.to_owned();
    }
    let mut end = limit - MARKER.len();
    while !summary.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MARKER}", &summary[..end])
}

/// The user turn an announcement renders as in the model's history
/// (section 7.2), as the protocol crate renders it for the clients too.
pub(crate) use cookie_agent_protocol::model_text::deferred_tools_announcement as render_announcement;

#[cfg(test)]
mod tests;
