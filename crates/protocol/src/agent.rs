use std::{borrow::Cow, collections::BTreeSet, fmt};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::{
    AgentId, ModelKey, ModelSelection, PersistedModelBinding, RuntimeId, Sha256Digest,
    WildcardPattern,
};

/// A value this build does not know reads as `internal`: an internal agent,
/// which is neither runnable as a root nor a delegation target.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AgentMode {
    Primary,
    Subagent,
    All,
    #[serde(other)]
    Internal,
}

/// The permission action a tool is checked under: a free-form label the tool
/// declares, matching `[a-z][a-z0-9_]{0,31}`. Rules name actions; an action
/// no rule names is denied.
///
/// The constants are the actions of the tools Cookie Agent ships. The daemon
/// gives three groups of them meaning: [`Self::is_path`] actions take file
/// paths as resources, [`Self::is_command`] takes shell commands, and
/// [`Self::is_base_layer`] actions belong to the daemon's own tools. Every
/// other action is opaque: its resources match rules as plain wildcard
/// patterns.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PermissionAction(Cow<'static, str>);

impl PermissionAction {
    pub const READ: Self = Self(Cow::Borrowed("read"));
    pub const WRITE: Self = Self(Cow::Borrowed("write"));
    pub const BASH: Self = Self(Cow::Borrowed("bash"));
    /// Starting, resuming, and reading subagents (`delegate_subagent`,
    /// `read_subagent_result`); the resource is the agent's ID, and
    /// `subagent@<runtime>` limits the runtimes a root gives its child.
    pub const SUBAGENT: Self = Self(Cow::Borrowed("subagent"));
    pub const MESSAGE: Self = Self(Cow::Borrowed("message"));
    pub const MCP: Self = Self(Cow::Borrowed("mcp"));
    /// Fetching URLs (`web_fetch`).
    pub const WEB_FETCH: Self = Self(Cow::Borrowed("web_fetch"));
    /// Searching and reading memory (`memory_search`, `memory_read`).
    pub const MEMORY: Self = Self(Cow::Borrowed("memory"));
    /// Writing, editing, and deleting memory (`memory_write`,
    /// `memory_edit`, `memory_delete`).
    pub const MEMORY_WRITE: Self = Self(Cow::Borrowed("memory_write"));
    /// Listing, creating, changing, running, and deleting cron jobs
    /// (`cron_create`, `cron_list`, `cron_update`, `cron_delete`,
    /// `cron_run`); the resource is a job's target kind.
    pub const CRON: Self = Self(Cow::Borrowed("cron"));
    /// Attaching and detaching machines (`attach_machine`,
    /// `detach_machine`); checked on the target runtime, with the workspace
    /// as resource. `list_runtimes` declares no permission and comes with
    /// this action or [`Self::SUBAGENT`].
    pub const MACHINE: Self = Self(Cow::Borrowed("machine"));
    /// Reading, showing, writing, and deleting assets (`asset_read`,
    /// `show_asset`, `asset_list`, `asset_write`, `asset_delete`); the
    /// resource is what the call does: `read`, `write`, or `delete`
    /// (`docs/site/specs/assets.md` section 6).
    pub const ASSET: Self = Self(Cow::Borrowed("asset"));
    /// Making public share links to assets and web forwards
    /// (`share_link`); the resource is what is shared, `asset` or `forward`
    /// (`docs/site/specs/share-links.md` section 7.2).
    pub const SHARE: Self = Self(Cow::Borrowed("share"));
    /// Listing, creating, changing, and deleting webhooks
    /// (`webhook_create`, `webhook_list`, `webhook_update`,
    /// `webhook_delete`); the resource is a webhook's target kind
    /// (`docs/site/specs/webhooks.md` section 9.1, client protocol 1.96.0).
    pub const WEBHOOK: Self = Self(Cow::Borrowed("webhook"));
    /// Making, listing, and deleting forwards (`forward_create`,
    /// `forward_list`, `forward_delete`); the resource is what the call
    /// does, `create`, `read`, or `delete`, and a listener on an address
    /// that is not loopback is also checked as `public`
    /// (`docs/site/specs/forwards.md` section 7).
    pub const FORWARD: Self = Self(Cow::Borrowed("forward"));

    /// The actions of the tools Cookie Agent ships, in display order.
    pub const BUILT_IN: [Self; 15] = [
        Self::READ,
        Self::WRITE,
        Self::BASH,
        Self::SUBAGENT,
        Self::MESSAGE,
        Self::MCP,
        Self::WEB_FETCH,
        Self::MEMORY,
        Self::MEMORY_WRITE,
        Self::CRON,
        Self::MACHINE,
        Self::ASSET,
        Self::SHARE,
        Self::WEBHOOK,
        Self::FORWARD,
    ];

    pub const MAX_LEN: usize = 32;

    pub fn new(value: impl Into<String>) -> Result<Self, PermissionActionError> {
        let value = value.into();
        let valid = value.len() <= Self::MAX_LEN
            && value.bytes().enumerate().all(|(index, byte)| {
                byte.is_ascii_lowercase() || (index > 0 && (byte.is_ascii_digit() || byte == b'_'))
            })
            && !value.is_empty();
        if !valid {
            return Err(PermissionActionError::Invalid(value));
        }
        Ok(Self(Cow::Owned(value)))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether resources are file paths: rules may use `${workspace_dir}`,
    /// and a relative resource resolves against the tool's workspace.
    #[must_use]
    pub fn is_path(&self) -> bool {
        *self == Self::READ || *self == Self::WRITE
    }

    /// Whether resources are shell commands, approved by command prefix and
    /// run against the shell and working directory the runtime resolves at
    /// preparation.
    #[must_use]
    pub fn is_command(&self) -> bool {
        *self == Self::BASH
    }

    /// Whether a tool's resource is its own published name (`mcp`), known
    /// when the tool list is built, so each tool is offered by its own
    /// rules rather than by the action (`docs/site/specs/mcp-tool-filters.md`
    /// section 3).
    #[must_use]
    pub fn is_tool_name(&self) -> bool {
        *self == Self::MCP
    }

    /// Whether the action belongs to the daemon's base-layer tools, which no
    /// runtime selector reaches, except `subagent@<runtime>`: it checks a
    /// delegation that gives the child that runtime.
    #[must_use]
    pub fn is_base_layer(&self) -> bool {
        *self == Self::SUBAGENT || *self == Self::MESSAGE
    }

    /// Whether a rule for the action may carry a runtime selector
    /// (`action@runtime_id`): every action but `message`, which belongs to
    /// the base layer. `subagent@<runtime>` limits where a root
    /// delegates (`docs/site/specs/runtime-delegation.md` section 3).
    #[must_use]
    pub fn takes_runtime_selector(&self) -> bool {
        !self.is_base_layer() || *self == Self::SUBAGENT
    }

    /// Refuses `runtime` as a selector of this action when the action takes
    /// none, naming the key the way it is written.
    pub fn check_runtime_selector(&self, runtime: Option<&RuntimeId>) -> Result<(), String> {
        match runtime {
            Some(runtime) if !self.takes_runtime_selector() => Err(format!(
                "`{self}@{runtime}`: `message` belongs to the base layer and takes no runtime selector"
            )),
            _ => Ok(()),
        }
    }
}

/// Parses a permission rule key written `action` or `action@runtime_id`
/// (`bash@labpc`), as agent documents and clients write them.
pub fn parse_permission_key(value: &str) -> Result<(PermissionAction, Option<RuntimeId>), String> {
    match value.split_once('@') {
        Some((action, runtime)) => parse_permission_key_parts(action, Some(runtime)),
        None => parse_permission_key_parts(value, None),
    }
}

/// Parses a permission rule key from its action and its optional runtime
/// selector, refusing a selector the action takes none of.
pub fn parse_permission_key_parts(
    action: &str,
    runtime: Option<&str>,
) -> Result<(PermissionAction, Option<RuntimeId>), String> {
    let action = PermissionAction::new(action).map_err(|error| error.to_string())?;
    let runtime = runtime
        .map(|runtime| {
            RuntimeId::new(runtime).map_err(|_| {
                format!("invalid runtime selector `{runtime}`; expected [a-z][a-z0-9_]{{0,31}}")
            })
        })
        .transpose()?;
    action.check_runtime_selector(runtime.as_ref())?;
    Ok((action, runtime))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PermissionActionError {
    Invalid(String),
}

impl fmt::Display for PermissionActionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(value) => write!(
                formatter,
                "invalid permission action `{value}`; expected [a-z][a-z0-9_]{{0,31}}"
            ),
        }
    }
}

impl std::error::Error for PermissionActionError {}

impl fmt::Display for PermissionAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Serialize for PermissionAction {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PermissionAction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for PermissionAction {
    fn inline_schema() -> bool {
        true
    }
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PermissionAction")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^[a-z][a-z0-9_]{0,31}$",
            "description": "Permission action a tool declares, such as `read`, `bash`, or a runtime's own action."
        })
    }
}

/// A value this build does not know reads as `ask`: asking, the effect that
/// never runs a call unapproved.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum PermissionEffect {
    Allow,
    Deny,
    #[serde(other)]
    Ask,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PermissionRule {
    pub action: PermissionAction,
    /// Runtime selector (`bash@labpc`): the rule applies only to tools of
    /// runtimes with this runtime ID. Absent, it applies everywhere,
    /// including the base layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub resource: WildcardPattern,
    pub effect: PermissionEffect,
}

impl PermissionRule {
    /// A rule with no runtime selector.
    #[must_use]
    pub const fn new(
        action: PermissionAction,
        resource: WildcardPattern,
        effect: PermissionEffect,
    ) -> Self {
        Self {
            action,
            runtime: None,
            resource,
            effect,
        }
    }

    /// Whether the rule applies to a tool of the runtime with ID `runtime`
    /// (`None` for the base layer).
    #[must_use]
    pub fn applies_to(&self, runtime: Option<&str>) -> bool {
        self.runtime
            .as_ref()
            .is_none_or(|selector| Some(selector.as_str()) == runtime)
    }
}

/// The action, machine selector and resource that identify a session rule.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PermissionRuleKey {
    pub action: PermissionAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    pub resource: WildcardPattern,
}

impl PermissionRuleKey {
    #[must_use]
    pub fn with_effect(&self, effect: PermissionEffect) -> PermissionRule {
        PermissionRule {
            action: self.action.clone(),
            runtime: self.runtime.clone(),
            resource: self.resource.clone(),
            effect,
        }
    }

    #[must_use]
    pub fn identifies(&self, rule: &PermissionRule) -> bool {
        self.action == rule.action && self.runtime == rule.runtime && self.resource == rule.resource
    }

    fn identity(&self) -> (&str, Option<&str>, &str) {
        (
            self.action.as_str(),
            self.runtime.as_ref().map(RuntimeId::as_str),
            self.resource.as_str(),
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ReviewerPermissionAttribution {
    pub approval_id: crate::ApprovalId,
    #[schemars(length(min = 1, max = 300))]
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ReviewerPermissionRule {
    pub key: PermissionRuleKey,
    pub attribution: ReviewerPermissionAttribution,
}

/// Offers an allow rule during approvals. This is not a permission rule.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PermissionRuleSuggestion {
    pub key: PermissionRuleKey,
    pub enabled: bool,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
pub struct SessionPermissionOverlay {
    #[schemars(length(max = 256))]
    pub rules: Vec<PermissionRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub reviewer_rules: Vec<ReviewerPermissionRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub suggestions: Vec<PermissionRuleSuggestion>,
}

impl SessionPermissionOverlay {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            rules: Vec::new(),
            reviewer_rules: Vec::new(),
            suggestions: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), AgentSchemaError> {
        if self.rules.len().saturating_add(self.reviewer_rules.len()) > 256 {
            return Err(AgentSchemaError::InvalidListBounds);
        }
        let mut keys = BTreeSet::new();
        if !self.rules.iter().all(|rule| {
            keys.insert((
                rule.action.as_str(),
                rule.runtime.as_ref().map(RuntimeId::as_str),
                rule.resource.as_str(),
            ))
        }) || !self
            .reviewer_rules
            .iter()
            .all(|rule| keys.insert(rule.key.identity()))
        {
            return Err(AgentSchemaError::DuplicatePermissionRule);
        }
        if self.reviewer_rules.iter().any(|rule| {
            let reason = &rule.attribution.reason;
            reason.trim().is_empty()
                || reason.chars().any(char::is_control)
                || reason.chars().count() > crate::MAX_APPROVAL_RATIONALE_CHARS
        }) {
            return Err(AgentSchemaError::InvalidPermissionAttribution);
        }
        Self::validate_suggestions(&self.suggestions)
    }

    pub fn validate_suggestions(
        suggestions: &[PermissionRuleSuggestion],
    ) -> Result<(), AgentSchemaError> {
        if suggestions.len() > 64 {
            return Err(AgentSchemaError::InvalidListBounds);
        }
        let mut keys = BTreeSet::new();
        if !suggestions
            .iter()
            .all(|suggestion| keys.insert(suggestion.key.identity()))
        {
            return Err(AgentSchemaError::DuplicatePermissionRule);
        }
        Ok(())
    }
}

impl Default for SessionPermissionOverlay {
    fn default() -> Self {
        Self::empty()
    }
}

impl<'de> Deserialize<'de> for SessionPermissionOverlay {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            rules: Vec<PermissionRule>,
            #[serde(default)]
            reviewer_rules: Vec<ReviewerPermissionRule>,
            #[serde(default)]
            suggestions: Vec<PermissionRuleSuggestion>,
        }
        let Wire {
            rules,
            reviewer_rules,
            suggestions,
        } = Wire::deserialize(deserializer)?;
        let value = Self {
            rules,
            reviewer_rules,
            suggestions,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDocumentSource {
    BuiltIn,
    User,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
pub struct FrozenDelegationPolicy {
    #[schemars(length(min = 1, max = 256))]
    pub targets: Vec<AgentId>,
    pub effective_depth_ceiling: u32,
}
impl FrozenDelegationPolicy {
    pub fn validate(&self) -> Result<(), AgentSchemaError> {
        if self.targets.is_empty() || self.targets.len() > 256 {
            return Err(AgentSchemaError::InvalidDelegationTargets);
        }
        if self.targets.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(AgentSchemaError::InvalidDelegationTargets);
        }
        Ok(())
    }
}
impl<'de> Deserialize<'de> for FrozenDelegationPolicy {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            targets: Vec<AgentId>,
            effective_depth_ceiling: u32,
        }
        let w = Wire::deserialize(d)?;
        let value = Self {
            targets: w.targets,
            effective_depth_ceiling: w.effective_depth_ceiling,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize)]
pub struct AgentSnapshot {
    pub agent: AgentId,
    pub mode: AgentMode,
    #[schemars(with = "AgentDescriptionSchema")]
    pub description: String,
    pub document_source: AgentDocumentSource,
    pub document_fingerprint: Sha256Digest,
    #[schemars(with = "AgentPromptSchema")]
    pub composed_prompt: String,
    pub prompt_fingerprint: Sha256Digest,
    pub max_output_tokens: u64,
    #[schemars(length(max = 256))]
    pub permissions: Vec<PermissionRule>,
    #[serde(deserialize_with = "crate::deserialize_required_option")]
    #[schemars(with = "crate::NullableSchema<FrozenDelegationPolicy>", required)]
    pub delegation: Option<FrozenDelegationPolicy>,
    #[schemars(length(min = 1, max = 256))]
    pub fallback_chain: Vec<PersistedModelBinding>,
    /// Where the run's fallback starts in `fallback_chain`: the run's model
    /// is that entry, and its fallbacks are the entries after it.
    pub selected_suffix_start: u32,
    /// The document's `tool_groups` and `skills`
    /// (`docs/site/specs/session-tool-groups.md` section 5.3); empty when it
    /// names none, and in snapshots written before them.
    #[serde(default, skip_serializing_if = "crate::ToolExposure::is_empty")]
    pub exposure: crate::ToolExposure,
}

impl AgentSnapshot {
    pub const MAX_PROMPT_BYTES: usize = 128 * 1024;
    pub fn validate(&self) -> Result<(), AgentSchemaError> {
        if self.description.trim().is_empty()
            || self.description.len() > 512
            || self.description.chars().any(char::is_control)
        {
            return Err(AgentSchemaError::InvalidDescription);
        }
        if self.composed_prompt.trim().is_empty()
            || self.composed_prompt.len() > Self::MAX_PROMPT_BYTES
        {
            return Err(AgentSchemaError::InvalidPrompt);
        }
        if self.permissions.len() > 256
            || self.fallback_chain.is_empty()
            || self.fallback_chain.len() > 256
        {
            return Err(AgentSchemaError::InvalidListBounds);
        }
        let mut models = BTreeSet::<ModelKey>::new();
        if !self
            .fallback_chain
            .iter()
            .all(|binding| models.insert(binding.selection.model.clone()))
        {
            return Err(AgentSchemaError::DuplicateFallbackModel);
        }
        for binding in &self.fallback_chain {
            binding
                .validate()
                .map_err(|_| AgentSchemaError::InvalidModelBinding)?;
        }
        if self.selected_suffix_start as usize >= self.fallback_chain.len() {
            return Err(AgentSchemaError::InvalidSuffixStart);
        }
        if let Some(delegation) = &self.delegation {
            delegation.validate()?;
        }
        Ok(())
    }

    /// Checks that `selection` is the run this snapshot was frozen for: its
    /// agent, and exactly the fallback entry the run starts at.
    pub fn validate_selection(&self, selection: &RunSelection) -> Result<(), AgentSchemaError> {
        self.validate()?;
        if selection.agent != self.agent || self.selected_suffix()[0].selection != selection.model {
            return Err(AgentSchemaError::SelectionMismatch);
        }
        Ok(())
    }

    /// The run's model and its fallbacks, in order. Nonempty for a valid
    /// snapshot.
    #[must_use]
    pub fn selected_suffix(&self) -> &[PersistedModelBinding] {
        self.fallback_chain
            .get(self.selected_suffix_start as usize..)
            .unwrap_or_default()
    }
}
impl<'de> Deserialize<'de> for AgentSnapshot {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            agent: AgentId,
            mode: AgentMode,
            description: String,
            document_source: AgentDocumentSource,
            document_fingerprint: Sha256Digest,
            composed_prompt: String,
            prompt_fingerprint: Sha256Digest,
            max_output_tokens: u64,
            permissions: Vec<PermissionRule>,
            #[serde(deserialize_with = "crate::deserialize_required_option")]
            delegation: Option<FrozenDelegationPolicy>,
            fallback_chain: Vec<PersistedModelBinding>,
            selected_suffix_start: u32,
            #[serde(default)]
            exposure: crate::ToolExposure,
        }

        let w = Wire::deserialize(d)?;
        let value = Self {
            agent: w.agent,
            mode: w.mode,
            description: w.description,
            document_source: w.document_source,
            document_fingerprint: w.document_fingerprint,
            composed_prompt: w.composed_prompt,
            prompt_fingerprint: w.prompt_fingerprint,
            max_output_tokens: w.max_output_tokens,
            permissions: w.permissions,
            delegation: w.delegation,
            fallback_chain: w.fallback_chain,
            selected_suffix_start: w.selected_suffix_start,
            exposure: w.exposure,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RunSelection {
    pub agent: AgentId,
    #[serde(deserialize_with = "crate::deserialize_required_model_selection")]
    #[schemars(with = "crate::RequiredModelSelectionSchema")]
    pub model: ModelSelection,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_preset",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<AgentPresetNameSchema>")]
    pub preset: Option<String>,
    /// For an ACP agent, the runtime the user chose to run it on (client
    /// protocol 1.70.0; `docs/site/specs/acp-several-runtimes.md` section
    /// 3.7). Absent for a native model, and when the first attached runtime
    /// that offers the agent is to run it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_runtime: Option<crate::RuntimeId>,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentDescriptor {
    pub id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<AgentPresetNameSchema>")]
    pub preset: Option<String>,
    #[schemars(with = "AgentDescriptionSchema")]
    pub description: String,
    pub mode: AgentMode,
    pub enabled: bool,
    pub runnable_as_root: bool,
    #[schemars(with = "Vec<crate::RequiredModelSelectionSchema>")]
    #[schemars(length(max = 256))]
    pub resolved_fallback: Vec<ModelSelection>,
    #[schemars(length(max = 256))]
    pub delegation_targets: Vec<AgentId>,
    /// For an ACP agent exactly one runtime offers (client protocol
    /// 1.17.0): that runtime. Absent for the daemon's own agents and for an
    /// ACP agent several runtimes offer; [`Self::runtimes`] lists them all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<AgentRuntime>,
    /// For an ACP agent (client protocol 1.21.0): every runtime that offers
    /// it, by runtime ID. A session runs it on the one of its attached
    /// runtimes that offers it, and cannot run it with none or with two.
    /// Empty for the daemon's own agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub runtimes: Vec<AgentRuntime>,
    /// The configuration fields (`default_model`, `small_model`,
    /// `utility_model`) the agent's `models` entries name but that are not
    /// set, sorted (client protocol 1.22.0). Those entries are skipped; an
    /// agent with no other entry is unavailable until a field is set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 8))]
    pub unset_models: Vec<String>,
    /// An official agent the daemon keeps up to date, not one the user
    /// wrote (client protocol 1.56.0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub official: bool,
    /// An official agent's version (client protocol 1.56.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64))]
    pub official_version: Option<String>,
    /// Why the agent cannot run now, absent when it can (client protocol
    /// 1.72.0, `docs/site/specs/acp-onboarding.md` section 8). Clients list
    /// an unavailable root agent with the reason, and never select it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<AgentUnavailable>,
}

/// Why an agent cannot run (client protocol 1.72.0).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentUnavailable {
    pub reason: AgentUnavailableReason,
    /// For `inherit_missing`: the tree path the document inherits, such as
    /// `official_agents/primary.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 512))]
    pub target: Option<String>,
    /// For `no_model`: each entry of the agent's `models`, a field's
    /// expanded models included, and why it gave no model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 32))]
    pub entries: Vec<AgentModelEntryStatus>,
}

impl AgentUnavailable {
    /// One line saying why, such as "no model: `default_model` is not set",
    /// the same in every client, the CLI, and what the agents see.
    #[must_use]
    pub fn summary(&self) -> String {
        match self.reason {
            AgentUnavailableReason::Disabled => "it is turned off".to_owned(),
            AgentUnavailableReason::NoModel => {
                let mut parts = Vec::new();
                for entry in &self.entries {
                    let part = entry.summary();
                    if !parts.contains(&part) {
                        parts.push(part);
                    }
                }
                match parts.len() {
                    0 => "no model: its `models` name none".to_owned(),
                    1..=3 => format!("no model: {}", parts.join("; ")),
                    count => format!(
                        "no model: {}; and {} more",
                        parts[..3].join("; "),
                        count - 3
                    ),
                }
            }
            AgentUnavailableReason::InheritMissing => format!(
                "it inherits `{}`, which does not exist yet",
                self.target.as_deref().unwrap_or("another document")
            ),
            AgentUnavailableReason::AcpNotOffered => {
                "no runtime declares the ACP agent it runs".to_owned()
            }
            AgentUnavailableReason::AcpDeclarationDisabled => {
                "its ACP agent is turned off on every runtime".to_owned()
            }
            AgentUnavailableReason::AcpRuntimesUnavailable => {
                "no connected machine offers it".to_owned()
            }
            AgentUnavailableReason::Unknown => "it cannot run now".to_owned(),
        }
    }
}

impl AgentModelEntryStatus {
    /// Why this entry gave no model, as a phrase.
    #[must_use]
    pub fn summary(&self) -> String {
        let model = self
            .model
            .as_ref()
            .map_or_else(|| self.entry.clone(), ToString::to_string);
        match self.problem {
            AgentModelProblem::FieldUnset => {
                // `${small_model} → ${default_model}`: the field at the end.
                let field = self
                    .entry
                    .rsplit("${")
                    .next()
                    .and_then(|rest| rest.split('}').next())
                    .unwrap_or(&self.entry);
                format!("`{field}` is not set")
            }
            AgentModelProblem::ProviderNotConnected => format!(
                "provider `{}` is not connected ({model})",
                self.model
                    .as_ref()
                    .map_or_else(String::new, |key| key.provider_id().to_string())
            ),
            AgentModelProblem::ProviderNeedsSetup => format!(
                "provider `{}` needs setup ({model})",
                self.model
                    .as_ref()
                    .map_or_else(String::new, |key| key.provider_id().to_string())
            ),
            AgentModelProblem::ModelNotOffered => {
                format!("no connected provider offers `{model}`")
            }
            AgentModelProblem::VariantNotOffered => format!(
                "`{model}` has no variant `{}`",
                self.variant.as_deref().unwrap_or("?")
            ),
            AgentModelProblem::Unknown => format!("`{model}` cannot run"),
        }
    }
}

/// Why an agent cannot run. A value this build does not know reads as
/// `unknown`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AgentUnavailableReason {
    /// Its document says `enabled: false`.
    Disabled,
    /// Its `models` resolve to no available model.
    NoModel,
    /// Its document inherits one that does not exist (yet), such as an
    /// official agent before the first refresh.
    InheritMissing,
    /// An ACP agent's document names a declaration no runtime has.
    AcpNotOffered,
    /// Every runtime that declares the ACP agent has it turned off.
    AcpDeclarationDisabled,
    /// The ACP agent is declared and on, but every runtime that offers it
    /// is away.
    AcpRuntimesUnavailable,
    #[serde(other)]
    Unknown,
}

/// One `models` entry of an agent that has no model, and why it gave none.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentModelEntryStatus {
    /// The entry as written: a model key, or `${default_model}`-style
    /// variable.
    #[schemars(length(max = 300))]
    pub entry: String,
    /// The model it names, or for a field the expanded model this row is
    /// about; absent for an unset field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelKey>,
    pub problem: AgentModelProblem,
    /// For `variant_not_offered`: the variant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 128))]
    pub variant: Option<String>,
}

/// Why a `models` entry gave no model. A value this build does not know
/// reads as `unknown`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum AgentModelProblem {
    /// The entry names `default_model`, `small_model`, or `utility_model`,
    /// which is not set; `entry` names the variable.
    FieldUnset,
    /// The model's provider has no usable credentials: it is not connected.
    ProviderNotConnected,
    /// The model's provider needs setup values (region, deployment).
    ProviderNeedsSetup,
    /// No connected provider offers the model.
    ModelNotOffered,
    /// The model is available, but not in that variant.
    VariantNotOffered,
    #[serde(other)]
    Unknown,
}

/// A runtime that offers an ACP agent (`docs/site/specs/acp-agents.md`
/// section 3).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct AgentRuntime {
    /// The runtime that offers the agent.
    pub runtime_id: RuntimeId,
    /// The agent's ID on the runtime, the key of its declaration: the
    /// agent's own ID, or since client protocol 1.32.0 the declaration its
    /// document names (`acp.agent`), which several agents may share.
    pub agent: AgentId,
    /// Whether a session that attaches the runtime can use it now: the
    /// runtime is connected, or the daemon starts it on demand, and the
    /// declaration is enabled.
    pub available: bool,
    /// The config options a new ACP session of the agent on this runtime
    /// starts with, as the daemon last saw them, with the agent document's
    /// `acp.mode` and `acp.config` applied (client protocol 1.26.0). Empty
    /// until the agent has started a session there. A draft offers these
    /// before its session exists and sends its choices as
    /// `session.create`'s `agent_options`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub options: Vec<crate::AcpConfigOption>,
    /// The files the agent takes in a prompt (client protocol 1.26.0):
    /// images, audio, and text, as its last start on this runtime
    /// advertised them. Empty until the agent has started there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 8))]
    pub input_media: Vec<crate::InputMedia>,
}

struct AgentDescriptionSchema;
pub(crate) struct AgentPresetNameSchema;
struct AgentPromptSchema;
impl JsonSchema for AgentDescriptionSchema {
    fn inline_schema() -> bool {
        true
    }
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("AgentDescription")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"string","minLength":1,"maxLength":512,"pattern":"^(?=.*\\S)[^\\p{Cc}\\p{Cf}]+$"})
    }
}
impl JsonSchema for AgentPresetNameSchema {
    fn inline_schema() -> bool {
        true
    }
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("AgentPresetName")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"string","minLength":1,"maxLength":64,"pattern":"^[a-z0-9]+(?:-[a-z0-9]+)*$"})
    }
}
impl JsonSchema for AgentPromptSchema {
    fn inline_schema() -> bool {
        true
    }
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("AgentPrompt")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"string","minLength":1,"maxLength":131072,"pattern":"(?s)^(?=.*\\S).+$"})
    }
}
impl AgentDescriptor {
    pub fn validate(&self) -> Result<(), AgentSchemaError> {
        if self
            .preset
            .as_deref()
            .is_some_and(|name| !valid_preset_name(name))
        {
            return Err(AgentSchemaError::InvalidPreset);
        }
        if self.description.trim().is_empty()
            || self.description.len() > 512
            || self.description.chars().any(char::is_control)
        {
            return Err(AgentSchemaError::InvalidDescription);
        }
        if self.resolved_fallback.len() > 256
            || self.delegation_targets.len() > 256
            || self.runtimes.len() > 256
            || self.unset_models.len() > 8
            || self
                .unavailable
                .as_ref()
                .is_some_and(|unavailable| unavailable.entries.len() > 32)
        {
            return Err(AgentSchemaError::InvalidListBounds);
        }
        let mut models = BTreeSet::new();
        if !self
            .resolved_fallback
            .iter()
            .all(|selection| models.insert(selection.model.clone()))
        {
            return Err(AgentSchemaError::DuplicateFallbackModel);
        }
        if self
            .delegation_targets
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err(AgentSchemaError::InvalidDelegationTargets);
        }
        if self.runnable_as_root
            && (!self.enabled
                || matches!(self.mode, AgentMode::Subagent | AgentMode::Internal)
                || self.resolved_fallback.is_empty())
        {
            return Err(AgentSchemaError::InvalidRootRunnable);
        }
        Ok(())
    }
}

fn valid_preset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

pub(crate) fn deserialize_optional_preset<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let preset = Option::<String>::deserialize(deserializer)?;
    if preset
        .as_deref()
        .is_some_and(|name| !valid_preset_name(name))
    {
        return Err(serde::de::Error::custom(AgentSchemaError::InvalidPreset));
    }
    Ok(preset)
}
impl<'de> Deserialize<'de> for AgentDescriptor {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            id: AgentId,
            #[serde(default)]
            preset: Option<String>,
            description: String,
            mode: AgentMode,
            enabled: bool,
            runnable_as_root: bool,
            #[serde(deserialize_with = "crate::deserialize_required_model_selections")]
            resolved_fallback: Vec<ModelSelection>,
            delegation_targets: Vec<AgentId>,
            #[serde(default)]
            runtime: Option<AgentRuntime>,
            #[serde(default)]
            runtimes: Vec<AgentRuntime>,
            #[serde(default)]
            unset_models: Vec<String>,
            #[serde(default)]
            official: bool,
            #[serde(default)]
            official_version: Option<String>,
            #[serde(default)]
            unavailable: Option<AgentUnavailable>,
        }
        let w = Wire::deserialize(d)?;
        let value = Self {
            id: w.id,
            preset: w.preset,
            description: w.description,
            mode: w.mode,
            enabled: w.enabled,
            runnable_as_root: w.runnable_as_root,
            resolved_fallback: w.resolved_fallback,
            delegation_targets: w.delegation_targets,
            runtime: w.runtime,
            runtimes: w.runtimes,
            unset_models: w.unset_models,
            official: w.official,
            official_version: w.official_version,
            unavailable: w.unavailable,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentSchemaError {
    InvalidDelegationTargets,
    InvalidDescription,
    InvalidPreset,
    InvalidPrompt,
    InvalidListBounds,
    DuplicatePermissionRule,
    InvalidPermissionAttribution,
    DuplicateFallbackModel,
    InvalidModelBinding,
    InvalidSuffixStart,
    SelectionMismatch,
    InvalidRootRunnable,
}
impl fmt::Display for AgentSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self{Self::InvalidDelegationTargets=>"delegation targets must be a nonempty, strictly sorted unique list of at most 256 IDs",Self::InvalidDescription=>"agent description must be nonblank, control-free, and 1..=512 bytes",Self::InvalidPreset=>"agent preset must use lowercase alphanumeric segments separated by hyphens and contain at most 64 bytes",Self::InvalidPrompt=>"composed prompt must be nonblank and at most 128 KiB",Self::InvalidListBounds=>"agent list exceeds bounds or frozen fallback is empty",Self::DuplicatePermissionRule=>"session permission overlay rules must be unique by action, runtime and resource",Self::InvalidPermissionAttribution=>"reviewer permission rule needs a nonblank, control-free reason of at most 300 characters",Self::DuplicateFallbackModel=>"fallback chains may contain each model key at most once",Self::InvalidModelBinding=>"agent snapshot contains an invalid frozen model binding",Self::InvalidSuffixStart=>"selected_suffix_start must index the frozen fallback chain",Self::SelectionMismatch=>"run selection does not match the snapshot agent and selected fallback start",Self::InvalidRootRunnable=>"runnable_as_root contradicts enabled mode or fallback state"})
    }
}
impl std::error::Error for AgentSchemaError {}

/// The provider of the synthetic model an ACP agent's runs record
/// (`docs/site/specs/acp-agents.md` section 6): the agent chooses its own
/// model, so its runs name `acp/<agent ID>`.
pub const ACP_MODEL_PROVIDER: &str = "acp";

/// The synthetic model selection of ACP agent `agent`: `acp/<agent ID>`.
#[must_use]
pub fn acp_model_selection(agent: &AgentId) -> ModelSelection {
    ModelSelection {
        model: format!("{ACP_MODEL_PROVIDER}/{agent}")
            .parse()
            .expect("an agent ID is a model ID"),
        variant: None,
    }
}
