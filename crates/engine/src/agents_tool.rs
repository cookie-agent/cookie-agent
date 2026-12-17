//! `list_agents`, a tool of the `global` runtime (`docs/site/specs/cron.md`
//! section 8.1), provider `builtin.agents`: the agents a model may pick for
//! a delegation or a new-session cron job, with what each is and the
//! permissions a run of it starts with.
//!
//! It has no permission action of its own: composition offers it exactly
//! when the run is offered `delegate_subagent` or a cron tool, and it
//! reveals nothing the caller could not use. Like the memory tools, the
//! provider is built with the `global` runtime, before the engine exists,
//! and holds the engine through a handle bound once the engine is made.

use std::{
    fmt::Write as _,
    sync::{Arc, OnceLock, Weak},
};

use async_trait::async_trait;
use cookie_agent_protocol::{
    AgentId, ApprovalResourceSource, PermissionAction, PermissionRule,
    PersistedToolResult as ToolResult, PreparedBindingLifetime, RunId, RuntimeId, SessionId,
    WildcardPattern,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolCompletion, ToolConcurrency,
    ToolError, ToolExecutionContext, ToolPreparationContext, ToolProvider,
    ToolResultTruncationPolicy, ToolSpec,
    authoring::{parse_args, prepared_operation, prepared_resource, safe_title, schema},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Engine, runtime::Inner};

/// The provider's ID.
pub(crate) const PROVIDER_ID: &str = "builtin.agents";
pub(crate) const LIST_AGENTS: &str = "list_agents";

const DESCRIPTION: &str = "List the agents you can pick: for `subagent` the subagents `delegate_subagent` can start from here, for `cron` and `webhook` the agents a new-session cron job or webhook can run. It also lists the models these agents can take: every native model once, and each ACP agent's own model values. Each shows its mode, description, presets, models, and the permission rules its document declares, with the actions left to the daemon's defaults on one `defaults:` line; the defaults themselves are listed once at the end. An ACP agent (an external agent such as Claude Code, marked `acp`) shows the runtimes that offer it and whether it runs here, on the one attached runtime that offers it. Leave `for` out to list them all.";

/// What an agent is listed for.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Use {
    Subagent,
    Cron,
    Webhook,
}

#[derive(Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ListAgentsArgs {
    /// List only the agents usable for this; leave it out to list them all.
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    use_for: Option<Use>,
}

/// The `list_agents` tool, holding the engine once it is bound.
#[derive(Default)]
pub(crate) struct AgentsTool {
    engine: OnceLock<Weak<Inner>>,
}

impl AgentsTool {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Gives the provider its engine. Later calls are ignored.
    pub(crate) fn bind(&self, engine: &Engine) {
        let _ = self.engine.set(Arc::downgrade(&engine.inner));
    }

    fn engine(&self) -> Result<Engine, ToolError> {
        self.engine
            .get()
            .and_then(Weak::upgrade)
            .map(|inner| Engine { inner })
            .ok_or_else(|| ToolError::execution("the engine is gone"))
    }

    pub(crate) fn spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: ToolConcurrency::Parallel,
            result_truncation: ToolResultTruncationPolicy::OptOut,
            name: LIST_AGENTS.into(),
            permission_name: None,
            description: DESCRIPTION.into(),
            parameters: schema::<ListAgentsArgs>(),
        }
    }
}

/// `list_agents` as the `global` runtime publishes it, for the tool
/// reference.
#[must_use]
pub fn agents_tool_spec() -> ToolSpec {
    AgentsTool::spec()
}

fn check_name(tool: &str) -> Result<(), ToolError> {
    if tool == LIST_AGENTS {
        Ok(())
    } else {
        Err(ToolError::execution(format!(
            "the agents provider received another tool, `{tool}`"
        )))
    }
}

const fn effect_name(effect: cookie_agent_protocol::PermissionEffect) -> &'static str {
    match effect {
        cookie_agent_protocol::PermissionEffect::Allow => "allow",
        cookie_agent_protocol::PermissionEffect::Ask => "ask",
        cookie_agent_protocol::PermissionEffect::Deny => "deny",
    }
}

/// `rules` grouped by key (`action` or `action@runtime`) in first-seen
/// order, each with its rules' text: `allow` for a lone `*` rule, else
/// `pattern effect` per rule, joined by `; `.
fn key_lines<'a>(rules: impl IntoIterator<Item = &'a PermissionRule>) -> Vec<(String, String)> {
    let mut keys = Vec::<(String, Vec<&PermissionRule>)>::new();
    for rule in rules {
        let key = match &rule.runtime {
            Some(runtime) => format!("{}@{runtime}", rule.action),
            None => rule.action.to_string(),
        };
        match keys.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, group)) => group.push(rule),
            None => keys.push((key, vec![rule])),
        }
    }
    keys.into_iter()
        .map(|(key, group)| {
            let text = if let [rule] = group[..]
                && rule.resource.as_str() == "*"
            {
                effect_name(rule.effect).to_owned()
            } else {
                group
                    .iter()
                    .map(|rule| format!("{} {}", rule.resource.as_str(), effect_name(rule.effect)))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            (key, text)
        })
        .collect()
}

/// The permission lines of a run of `agent` with `rules`, each marked
/// whether the daemon supplied it: one line per key the document declares,
/// with `${agent_id}` expanded to `agent`, then one `defaults:` line naming
/// the actions whose rules are all the daemon's defaults.
fn permission_lines(agent: &AgentId, rules: &[(PermissionRule, bool)]) -> Vec<String> {
    let [agent_id, ..] = WildcardPattern::MEMORY_VARIABLES;
    let mut lines = key_lines(
        rules
            .iter()
            .filter(|(_, default)| !default)
            .map(|(rule, _)| rule),
    )
    .into_iter()
    .map(|(key, text)| format!("{key}: {}", text.replace(agent_id, agent.as_str())))
    .collect::<Vec<_>>();
    let mut defaults = Vec::<&str>::new();
    for (rule, _) in rules.iter().filter(|(_, default)| *default) {
        if !defaults.contains(&rule.action.as_str()) {
            defaults.push(rule.action.as_str());
        }
    }
    if !defaults.is_empty() {
        lines.push(format!("defaults: {}", defaults.join(", ")));
    }
    lines
}

/// The defaults section of `list_agents`: the daemon's default rules for a
/// root run (of a `primary` or `all` agent) when `root`, and for a subagent
/// (of a `subagent` or `all` agent) when `subagent`, each line noting the
/// modes it is limited to, from the same functions that supply them to runs
/// ([`crate::permissions::run_default_rules`]). `${agent_id}` reads as
/// `<agent id>`.
fn defaults_section(root: bool, subagent: bool) -> Vec<String> {
    use cookie_agent_config::AgentMode;
    let [agent_id, ..] = WildcardPattern::MEMORY_VARIABLES;
    let mut lines = vec!["Defaults (for actions an agent document names no key for):".to_owned()];
    let kinds = [
        (
            root,
            "as a root run",
            false,
            [AgentMode::All, AgentMode::Primary],
        ),
        (
            subagent,
            "as a subagent",
            true,
            [AgentMode::All, AgentMode::Subagent],
        ),
    ];
    for (_, title, delegated, modes) in kinds.into_iter().filter(|(shown, ..)| *shown) {
        // Each key's text, with the modes that get it, in first-seen order;
        // `all` agents come first, as they have every default either kind
        // has.
        let mut entries = Vec::<(String, String, Vec<AgentMode>)>::new();
        for mode in modes {
            let rules = crate::permissions::run_default_rules(mode, delegated);
            for (key, mut text) in key_lines(&rules) {
                // `message` follows the run's `subagent` rules, which the
                // agent's document may set.
                if key == PermissionAction::MESSAGE.as_str() {
                    if delegated {
                        "* allow; other_tree ask"
                    } else {
                        "as `subagent`: allow when a subagent rule allows, ask when one asks, \
                         else deny"
                    }
                    .clone_into(&mut text);
                }
                match entries
                    .iter_mut()
                    .find(|(existing, existing_text, _)| *existing == key && *existing_text == text)
                {
                    Some((.., with)) => with.push(mode),
                    None => entries.push((key, text, vec![mode])),
                }
            }
        }
        lines.push(format!("  {title}:"));
        for (key, text, with) in entries {
            let text = text.replace(agent_id, "<agent id>");
            if with.len() == modes.len() {
                lines.push(format!("    {key}: {text}"));
            } else {
                let names = with.iter().map(|mode| mode_name(*mode)).collect::<Vec<_>>();
                lines.push(format!(
                    "    {key}: {text} (only agents of mode {})",
                    names.join(" or ")
                ));
            }
        }
    }
    if crate::permissions::run_default_rules(AgentMode::Internal, false)
        .iter()
        .all(|rule| rule.effect == cookie_agent_protocol::PermissionEffect::Deny)
    {
        lines.push("  Internal agents are denied every action.".to_owned());
    }
    lines
}

/// What each rule variable that `text` uses stands for, as one line.
fn variables_line(text: &str) -> Option<String> {
    let [_, session_machine, session_project] = WildcardPattern::MEMORY_VARIABLES;
    let meanings = [
        (
            session_machine,
            "each machine the session's attachments run on",
        ),
        (session_project, "the session's project"),
        (
            WildcardPattern::WORKSPACE_DIR_EXPRESSION,
            "the session's workspace",
        ),
    ]
    .into_iter()
    .filter(|(variable, _)| text.contains(variable))
    .map(|(variable, meaning)| format!("{variable} is {meaning}"))
    .collect::<Vec<_>>();
    (!meanings.is_empty()).then(|| format!("  Variables: {}.", meanings.join("; ")))
}

/// Whether an ACP agent runs with the runtimes `attached`: on the one
/// that offers it, or why not.
fn acp_placement_line(
    offers: &crate::runtime_snapshot::AcpOffers,
    attached: &[RuntimeId],
) -> String {
    let offering = offers
        .offers
        .iter()
        .filter(|offer| attached.contains(&offer.runtime))
        .collect::<Vec<_>>();
    match offering[..] {
        [] => format!(
            "no — needs one of: {} attached",
            crate::runtime_snapshot::join_runtimes(&offers.runtimes())
        ),
        [offer] if !offer.enabled => format!("no — disabled on runtime {}", offer.runtime),
        [offer] if !offer.connected => {
            format!("no — runtime {} is not connected", offer.runtime)
        }
        [offer] => format!("yes, on runtime {}", offer.runtime),
        _ => format!(
            "no — {} attached runtimes offer it: {}",
            if offering.len() == 2 {
                "two"
            } else {
                "several"
            },
            offering
                .iter()
                .map(|offer| offer.runtime.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The values of the model option an ACP agent offered on any runtime it
/// has started on, in the order first seen, each once.
fn acp_model_values(offers: &crate::runtime_snapshot::AcpOffers) -> Vec<String> {
    let mut values = Vec::<String>::new();
    for offer in &offers.offers {
        let Some(option) = crate::runtime::acp::options::model_option(&offer.known.options) else {
            continue;
        };
        for value in &option.values {
            if !values.contains(&value.value) {
                values.push(value.value.clone());
            }
        }
    }
    values
}

/// What the three model names point to now, then every available model of
/// the runtime grouped by provider.
fn native_models_text(
    runtime: &crate::runtime_snapshot::PublishedRuntime,
    config: &cookie_agent_config::EngineConfig,
) -> String {
    let variables = crate::runtime_snapshot::ModelVariables::of(config);
    let names = cookie_agent_config::ModelField::ALL.map(|field| {
        let models = variables
            .expand(&runtime.models, field, None, &mut Vec::new())
            .into_iter()
            .map(|expanded| expanded.model.to_string())
            .collect::<Vec<_>>();
        (field.name(), models)
    });
    // The map is ordered by key, which sorts by provider, then model.
    let available = runtime
        .models
        .models()
        .iter()
        .filter(|(_, model)| {
            model.model.status == cookie_agent_models::compiler::CompiledModelStatus::Available
        })
        .map(|(key, _)| key.to_string());
    format_native_models(&names, available)
}

/// The native models block: the names line, then one line per provider with
/// its models, from `available` model keys sorted by provider, then model.
/// A name with no models is not set.
fn format_native_models(
    names: &[(&str, Vec<String>)],
    available: impl IntoIterator<Item = String>,
) -> String {
    let names = names
        .iter()
        .map(|(name, models)| {
            if models.is_empty() {
                format!("{name} = not set")
            } else {
                format!("{name} = {}", models.join(", "))
            }
        })
        .collect::<Vec<_>>();
    let mut text = format!(
        "Native models, for any native agent here:\n  {}",
        names.join("; ")
    );
    let mut providers = Vec::<(String, Vec<String>)>::new();
    for key in available {
        let Some((provider, model)) = key.split_once('/') else {
            continue;
        };
        match providers.last_mut() {
            Some((last, models)) if last == provider => models.push(model.to_owned()),
            _ => providers.push((provider.to_owned(), vec![model.to_owned()])),
        }
    }
    for (provider, models) in providers {
        let _ = write!(text, "\n  {provider}/: {}", models.join(", "));
    }
    text
}

fn mode_name(mode: cookie_agent_config::AgentMode) -> String {
    serde_json::to_value(mode)
        .ok()
        .and_then(|mode| mode.as_str().map(str::to_owned))
        .unwrap_or_default()
}

impl Engine {
    /// The text of `list_agents` for the active run `run` of `session`.
    fn list_agents_text(
        &self,
        session: SessionId,
        run: RunId,
        filter: Option<Use>,
    ) -> Result<String, ToolError> {
        let policy = self
            .active_run_policy(run)
            .ok_or_else(|| ToolError::execution("the calling run is not active"))?;
        let projection = self
            .inner
            .store
            .get(session)
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let depth = match projection.meta.origin {
            cookie_agent_protocol::SessionOrigin::Delegated { depth, .. } => depth,
            cookie_agent_protocol::SessionOrigin::Root => 0,
        };
        let config = self.inner.config.load();
        let attached = self
            .session_runtime_ids(session)
            .map_err(|error| ToolError::execution(error.to_string()))?;
        Ok(render_agent_list(
            &policy,
            &projection.permission_overlay,
            depth,
            filter,
            &self.current_runtime(),
            &attached,
            &config.runtime,
        ))
    }
}

/// What `list_agents` shows a run of `policy` at `depth`, with `overlay`
/// as its session's overlay: every enabled non-internal agent of the run's
/// registry it can use, for delegation (its delegation targets at that
/// depth) and for a new-session cron job (any, when the run is offered the
/// cron tools), as `filter` narrows it. An ACP agent says which runtimes
/// offer it and whether it can run with `attached`, the session's runtimes
/// (a delegated child inherits them).
pub(crate) fn render_agent_list(
    policy: &crate::policy::FrozenRunPolicy,
    overlay: &cookie_agent_protocol::SessionPermissionOverlay,
    depth: u32,
    filter: Option<Use>,
    runtime: &crate::runtime_snapshot::PublishedRuntime,
    attached: &[RuntimeId],
    config: &cookie_agent_config::EngineConfig,
) -> String {
    let delegate_targets = policy.delegate_targets(depth);
    // A new-session webhook runs its agent as a root too
    // (`docs/site/specs/webhooks.md` section 9.2).
    let offered = |action: &PermissionAction| {
        crate::permissions::tool_visible(
            &policy.agent.permissions,
            Some(overlay),
            action,
            Some(RuntimeId::GLOBAL),
        )
    };
    let cron_offered = offered(&PermissionAction::CRON);
    let webhook_offered = offered(&PermissionAction::WEBHOOK);
    let wants = |use_for: Use| filter.is_none_or(|filter| filter == use_for);
    let presets_of = |agent: &AgentId| {
        runtime
            .agent_presets
            .iter()
            .filter(|(_, registry)| registry.get(agent).is_some())
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    let mut output = String::new();
    let (mut shows_root, mut shows_subagent) = (false, false);
    let mut lists_native = false;
    for (id, agent) in policy.registry.agents() {
        let frontmatter = &agent.document.frontmatter;
        if !frontmatter.enabled || frontmatter.mode == cookie_agent_config::AgentMode::Internal {
            continue;
        }
        let mut uses = Vec::new();
        if wants(Use::Subagent) && delegate_targets.contains(id) {
            uses.push("subagent");
        }
        // A new-session job runs its agent as a root, which only `primary`
        // and `all` agents can be (cron_create refuses the others).
        let runs_as_root = matches!(
            frontmatter.mode,
            cookie_agent_config::AgentMode::Primary | cookie_agent_config::AgentMode::All
        );
        if wants(Use::Cron) && cron_offered && runs_as_root {
            uses.push("cron");
        }
        if wants(Use::Webhook) && webhook_offered && runs_as_root {
            uses.push("webhook");
        }
        let as_root = uses.contains(&"cron") || uses.contains(&"webhook");
        if uses.is_empty() {
            continue;
        }
        lists_native |= agent.acp.is_none();
        let mode = mode_name(frontmatter.mode);
        let tag = if agent.acp.is_some() { ", acp" } else { "" };
        let _ = writeln!(output, "{id} ({mode}{tag}) — {}", frontmatter.description);
        if let Some(unavailable) = &agent.unavailable {
            let _ = writeln!(output, "  unavailable: {}", unavailable.summary());
        }
        if let Some(offers) = &agent.acp {
            let runtimes = crate::runtime_snapshot::join_runtimes(&offers.runtimes());
            if offers.declaration() != id {
                let _ = writeln!(output, "  acp agent: {}", offers.declaration());
            }
            let _ = writeln!(output, "  offered by runtimes: {runtimes}");
            let _ = writeln!(
                output,
                "  runs here: {}",
                acp_placement_line(offers, attached)
            );
        }
        let presets = presets_of(id);
        if !presets.is_empty() {
            let _ = writeln!(output, "  presets: {}", presets.join(", "));
        }
        let models = agent
            .resolved_fallback
            .iter()
            .map(|fallback| match fallback {
                crate::runtime_snapshot::ResolvedAgentFallback::Selection { selection, .. } => {
                    match &selection.variant {
                        Some(variant) => format!("{} ({variant})", selection.model),
                        None => selection.model.to_string(),
                    }
                }
                crate::runtime_snapshot::ResolvedAgentFallback::ParentModel { .. } => {
                    "the parent's model".to_owned()
                }
            })
            .collect::<Vec<_>>();
        if let Some(offers) = &agent.acp {
            // An ACP agent's `models` are its own model and effort values.
            let models = frontmatter
                .acp
                .as_ref()
                .map(|settings| {
                    crate::runtime::acp::options::document_models(settings)
                        .into_iter()
                        .map(|choice| match &choice.variant {
                            Some(variant) => format!("{} ({variant})", choice.model),
                            None => choice.model.clone(),
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if models.is_empty() {
                let _ = writeln!(output, "  models: this agent chooses its own default model");
            } else {
                let _ = writeln!(output, "  models: {}", models.join(", "));
            }
            let values = acp_model_values(offers);
            if values.is_empty() {
                let _ = writeln!(
                    output,
                    "  model values: none known yet (the agent has not started on any runtime)"
                );
            } else {
                let _ = writeln!(output, "  model values: {}", values.join(", "));
            }
        } else if !models.is_empty() {
            let _ = writeln!(output, "  models: {}", models.join(", "));
        }
        let _ = writeln!(output, "  usable for: {}", uses.join(", "));
        // A new-session job runs the agent as a root; a delegation as a
        // delegated run, whose defaults differ.
        let root = crate::permissions::agent_rules_with_sources(&agent.document, false);
        let delegated = crate::permissions::agent_rules_with_sources(&agent.document, true);
        let blocks = match (as_root, uses.contains(&"subagent")) {
            (true, true) if root != delegated => vec![
                ("permissions as a root run", root),
                ("permissions as a subagent", delegated),
            ],
            (true, _) => vec![("permissions", root)],
            (false, _) => vec![("permissions", delegated)],
        };
        shows_root |= as_root;
        shows_subagent |= uses.contains(&"subagent");
        for (title, rules) in blocks {
            let _ = writeln!(output, "  {title}:");
            for line in permission_lines(id, &rules) {
                let _ = writeln!(output, "    {line}");
            }
        }
    }
    if output.is_empty() {
        return "No agents are usable from here.".to_owned();
    }
    output.push('\n');
    if lists_native {
        output.push_str(&native_models_text(runtime, config));
        output.push_str("\n\n");
    }
    for line in defaults_section(shows_root, shows_subagent) {
        let _ = writeln!(output, "{line}");
    }
    if let Some(line) = variables_line(&output) {
        let _ = writeln!(output, "{line}");
    }
    output.push_str("\nWhatever no rule matches asks.");
    output
}

impl AgentsTool {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "agents",
        "The agents this session can delegate to or schedule, and what each is for.",
    );
}
#[async_trait]
impl ToolProvider for AgentsTool {
    fn provider_id(&self) -> &'static str {
        PROVIDER_ID
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![Self::spec()])
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        check_name(tool_name)?;
        Ok(None)
    }

    fn get_permission_resource(
        &self,
        name: &str,
        _arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        check_name(name)?;
        Ok((None, None))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        check_name(name)?;
        Ok(arguments
            .get("for")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        if call.name != LIST_AGENTS {
            return cookie_agent_runtime_api::tool_title_only(&call.name);
        }
        let primary = call
            .arguments
            .get("for")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        crate::base_tools::base_presentation(
            "List agents",
            cookie_agent_protocol::ToolHint::SEARCH,
            primary,
            Vec::new(),
        )
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        check_name(&call.name)?;
        let engine = self.engine()?;
        let args: ListAgentsArgs = parse_args(LIST_AGENTS, call.arguments)?;
        let resource = prepared_resource(
            PermissionAction::SUBAGENT,
            "agents",
            b"agents",
            b"agents",
            PreparedBindingLifetime::RestartStable,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let operation = prepared_operation(
            LIST_AGENTS,
            &args,
            vec![(PermissionAction::SUBAGENT, "list_agents")],
            vec![resource],
            &ctx.context_bytes(),
        )?;
        let normalized =
            serde_json::to_value(&args).map_err(|error| ToolError::execution(error.to_string()))?;
        PreparedTool::new(
            operation,
            normalized,
            None,
            Box::new(AgentsExecutor {
                engine,
                filter: args.use_for,
            }),
        )
    }
}

struct AgentsExecutor {
    engine: Engine,
    filter: Option<Use>,
}

#[async_trait]
impl PreparedExecutor for AgentsExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        let engine = self.engine;
        let filter = self.filter;
        let (session, run) = (context.session, context.run);
        let output =
            tokio::task::spawn_blocking(move || engine.list_agents_text(session, run, filter))
                .await
                .map_err(|error| ToolError::execution(format!("list_agents failed: {error}")))??;
        Ok(ToolCompletion::single(ToolResult {
            title: safe_title("Listed agents"),
            display: crate::base_tools::markdown_display(&format!("```text\n{output}\n```")),
            output,
            background: None,
            retained_output: None,
            metadata: serde_json::json!({}),
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{AgentId, RuntimeId};

    use super::{acp_model_values, acp_placement_line, format_native_models};
    use crate::runtime_snapshot::{AcpOffers, RuntimeAgent};

    fn offers(runtimes: &[(&str, bool, bool)]) -> AcpOffers {
        let id = AgentId::new("claude").unwrap();
        AcpOffers {
            offers: runtimes
                .iter()
                .map(|(runtime, enabled, connected)| RuntimeAgent {
                    id: id.clone(),
                    runtime: RuntimeId::new(*runtime).unwrap(),
                    agent: id.clone(),
                    description: String::new(),
                    enabled: *enabled,
                    connected: *connected,
                    known: Default::default(),
                })
                .collect(),
            id,
        }
    }

    #[test]
    fn an_acp_agent_says_whether_it_runs_with_the_sessions_runtimes() {
        let attached = |ids: &[&str]| {
            ids.iter()
                .map(|id| RuntimeId::new(*id).unwrap())
                .collect::<Vec<_>>()
        };
        let both = offers(&[("labpc", true, true), ("local", true, true)]);
        assert_eq!(
            acp_placement_line(&both, &attached(&["global", "local"])),
            "yes, on runtime local"
        );
        assert_eq!(
            acp_placement_line(&both, &attached(&["global"])),
            "no — needs one of: labpc, local attached"
        );
        assert_eq!(
            acp_placement_line(&both, &attached(&["labpc", "local"])),
            "no — two attached runtimes offer it: labpc, local"
        );
        let away = offers(&[("labpc", true, false), ("local", false, true)]);
        assert_eq!(
            acp_placement_line(&away, &attached(&["labpc"])),
            "no — runtime labpc is not connected"
        );
        assert_eq!(
            acp_placement_line(&away, &attached(&["local"])),
            "no — disabled on runtime local"
        );
    }

    #[test]
    fn the_native_models_are_grouped_by_provider_under_the_names_line() {
        let names = [
            ("default_model", vec!["anthropic/opus".to_owned()]),
            (
                "small_model",
                vec!["openai/mini".to_owned(), "deepseek/flash".to_owned()],
            ),
            ("utility_model", Vec::new()),
        ];
        let available = [
            "anthropic/haiku",
            "anthropic/opus",
            "custom.x/a/b",
            "openai/mini",
        ]
        .map(str::to_owned);
        assert_eq!(
            format_native_models(&names, available),
            "Native models, for any native agent here:\n  \
             default_model = anthropic/opus; small_model = openai/mini, deepseek/flash; \
             utility_model = not set\n  \
             anthropic/: haiku, opus\n  \
             custom.x/: a/b\n  \
             openai/: mini"
        );
    }

    #[test]
    fn an_acp_agents_model_values_come_from_every_runtime_it_started_on() {
        let option = |id: &str, category: Option<&str>, values: &[&str]| {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "name": id,
                "category": category,
                "current_value": values[0],
                "values": values
                    .iter()
                    .map(|value| serde_json::json!({"value": value, "name": value}))
                    .collect::<Vec<_>>(),
            }))
            .unwrap()
        };
        let mut offers = offers(&[("labpc", true, true), ("local", true, true)]);
        // Nothing known yet: no values.
        assert!(acp_model_values(&offers).is_empty());
        offers.offers[0].known.options = vec![
            option("effort", Some("thought_level"), &["low", "high"]),
            option("model", Some("model"), &["default", "opus", "sonnet"]),
        ];
        offers.offers[1].known.options = vec![option("model", Some("model"), &["sonnet", "haiku"])];
        assert_eq!(
            acp_model_values(&offers),
            ["default", "opus", "sonnet", "haiku"]
        );
    }
}
