//! The tool provider trait and the tool declarations it publishes.

use async_trait::async_trait;
use cookie_agent_protocol::{
    AgentId, BoundedDisplayText, PreparedPresentation, SafeDisplayText, SessionId, ToolCallId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{PreparedTool, ToolError, ToolPreparationContext};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionToolContext {
    pub session: SessionId,
    #[serde(skip)]
    prompt_delegate_targets: Option<Vec<(AgentId, String)>>,
}

impl SessionToolContext {
    #[must_use]
    pub const fn new(session: SessionId) -> Self {
        Self {
            session,
            prompt_delegate_targets: None,
        }
    }

    /// Context for composing a run's prompt, carrying the delegate targets
    /// frozen for that run.
    #[must_use]
    pub fn for_prompt_composition(
        session: SessionId,
        delegate_targets: Vec<(AgentId, String)>,
    ) -> Self {
        Self {
            session,
            prompt_delegate_targets: Some(delegate_targets),
        }
    }

    /// Delegate targets frozen for the run currently composing its prompt.
    pub fn prompt_delegate_targets(
        &self,
    ) -> Option<impl ExactSizeIterator<Item = (&AgentId, &str)>> {
        self.prompt_delegate_targets.as_ref().map(|targets| {
            targets
                .iter()
                .map(|(id, description)| (id, description.as_str()))
        })
    }
}

/// One labeled system-prompt section contributed by a tool provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptSection {
    /// Short human-meaningful title used to identify validation failures.
    pub title: String,
    /// Markdown-like body rendered inside the provider provenance wrapper.
    pub body: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ToolSpec {
    pub name: String,
    /// What happens when another source publishes the same name.
    #[serde(default)]
    pub collision: ToolCollision,
    /// The permission name the tool's calls are checked under; `None` for a
    /// tool that needs no permission: always published when its source offers
    /// it, and every call allowed without evaluating rules or asking.
    #[serde(default)]
    pub permission_name: Option<String>,
    pub description: String,
    pub parameters: Value,
    #[serde(default)]
    pub concurrency: ToolConcurrency,
    #[serde(default)]
    pub result_truncation: ToolResultTruncationPolicy,
    #[serde(default)]
    pub output: cookie_agent_protocol::ToolOutputDeclaration,
    /// The tool supports the background: the host adds a `background`
    /// argument to its schema and may detach its calls.
    #[serde(default)]
    pub background: bool,
    /// Whether a call runs in the background when the model omits the
    /// argument. Only valid with `background`.
    #[serde(default)]
    pub background_default: bool,
}

pub use cookie_agent_protocol::runtime_protocol::{
    ToolCollision, ToolConcurrency, ToolResultTruncationPolicy,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: Value,
}

/// A built-in provider's tool group, or one a runtime declares: the name
/// its deferred tools are announced under and a session's choices name,
/// what its tools are for, and whether it is deferred by default.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolGroup {
    pub name: std::borrow::Cow<'static, str>,
    pub summary: std::borrow::Cow<'static, str>,
    /// Deferred unless a choice says otherwise: a runtime's group that
    /// declares `default: deferred`. The built-in groups' deferral is
    /// `DEFERRED_BUILTIN_GROUPS`.
    pub deferred: bool,
}

impl ToolGroup {
    /// A built-in group, eager unless `DEFERRED_BUILTIN_GROUPS` names it.
    #[must_use]
    pub const fn new(name: &'static str, summary: &'static str) -> Self {
        Self {
            name: std::borrow::Cow::Borrowed(name),
            summary: std::borrow::Cow::Borrowed(summary),
            deferred: false,
        }
    }
}

#[async_trait]
pub trait ToolProvider: Send + Sync {
    /// Stable engine-facing identity used for system-prompt provenance labels.
    fn provider_id(&self) -> &'static str;

    /// Sections resolved once at run admission and frozen into the agent snapshot.
    fn prompt_sections(&self, _ctx: &SessionToolContext) -> Result<Vec<PromptSection>, ToolError> {
        Ok(Vec::new())
    }

    fn tools_for_session(&self, ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError>;

    /// The source this provider's tools compose under: the prefix a
    /// colliding tool of it is published with. `None` composes it under the
    /// attachment that offers it; a plugin names itself.
    fn composition_source(&self) -> Option<String> {
        None
    }

    /// Where `tool_name` comes from when it is not this provider's layer or
    /// runtime itself: a plugin's tool, or one an MCP server publishes
    /// through the provider. Clients see it on the call's presentation.
    fn tool_source(&self, _tool_name: &str) -> Option<ProvidedToolSource> {
        None
    }

    /// The group a built-in provider's tool `_tool` belongs to, with its
    /// summary: the group deferred tools are announced under (deferred tools
    /// in cookie, section 7.1) and a session's choices name (session tool
    /// groups, section 4). `None` groups them under the provider's ID with no
    /// summary; an MCP server's or a plugin's tools group under their own
    /// source.
    fn tool_group(&self, _tool: &str) -> Option<ToolGroup> {
        None
    }

    /// The summary of the source of `tool_name`, written by its author: an
    /// MCP server's `initialize` instructions, a plugin's declared summary.
    /// Announcements show it under the source's group.
    fn source_summary(&self, _tool_name: &str) -> Option<String> {
        None
    }

    /// Whether `tool_name` is sent up front on a model that loads deferred
    /// tools, whatever the deferral policy says: its source's
    /// `always_load` (deferred tools in cookie, section 10).
    fn always_load(&self, _tool_name: &str) -> bool {
        false
    }

    /// Claims a currently undiscovered dynamic tool, allowing preparation to make it available.
    fn permission_for_unlisted_tool(
        &self,
        _tool_name: &str,
    ) -> Result<Option<&'static str>, ToolError> {
        Ok(None)
    }
    /// The permission name of `tool_name`; `None` when it needs no
    /// permission.
    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError>
    where
        Self: Sized;
    /// The permission name and resource of `arguments`. The host asks only
    /// for a prepared call without a [`crate::PreparedDeclaration`]; a
    /// provider that cannot answer synchronously, such as a runtime behind
    /// the runtime protocol, reports both at preparation instead.
    fn get_permission_resource(
        &self,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError>;
    fn get_display_argument(&self, name: &str, arguments: &Value) -> Result<String, ToolError>;

    /// How clients show `call`. The host uses a prepared call's
    /// [`crate::PreparedDeclaration`] when it has one, and asks here
    /// otherwise, including for a call that failed to prepare.
    fn presentation(&self, call: &ToolCall) -> PreparedPresentation {
        match self.get_display_argument(&call.name, &call.arguments) {
            Ok(display) => tool_presentation(&call.name, &display),
            Err(_) => tool_title_only(&call.name),
        }
    }
    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError>;

    /// Native batch preparation with lexical workspace-instruction candidates.
    /// Ordinary preparation, including ACP and plugins, does not opt in.
    async fn prepare_parallel_with_agent_md(
        &self,
        ctx: ToolPreparationContext,
        calls: Vec<ToolCall>,
    ) -> Vec<Result<PreparedTool, ToolError>> {
        self.prepare_parallel(ctx, calls).await
    }

    /// Prepare one turn's parallel call batch. Providers whose calls may target
    /// the same mutable resource can chain preparation against successive states.
    async fn prepare_parallel(
        &self,
        ctx: ToolPreparationContext,
        calls: Vec<ToolCall>,
    ) -> Vec<Result<PreparedTool, ToolError>> {
        let mut prepared = Vec::with_capacity(calls.len());
        for call in calls {
            prepared.push(self.prepare(ctx.clone(), call).await);
        }
        prepared
    }
}

/// The source a provider names for one of its tools
/// ([`ToolProvider::tool_source`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProvidedToolSource {
    /// A tool of plugin `plugin`.
    Plugin { plugin: String },
    /// A tool of MCP server `server`.
    Mcp { server: String },
}

/// A call's presentation with only its tool name as the title.
#[must_use]
pub fn tool_title_only(name: &str) -> PreparedPresentation {
    PreparedPresentation::new(safe_display(name), None)
}

/// `Run` and the one-line `command` in backticks, the title of a shell
/// call. A command too long for a title is cut inside the quote and marked
/// `…`, so the title stays one closed quote and clients can tell that the
/// argument goes on past what the title shows.
#[must_use]
pub fn run_title(command: &str) -> String {
    const BEFORE: &str = "Run `";
    const CUT: &str = "…`";
    let whole = format!("{BEFORE}{command}`");
    if whole.len() <= SafeDisplayText::MAX_BYTES {
        return whole;
    }
    let budget = SafeDisplayText::MAX_BYTES - BEFORE.len() - CUT.len();
    let mut end = budget.min(command.len());
    while !command.is_char_boundary(end) {
        end -= 1;
    }
    format!("{BEFORE}{}{CUT}", command[..end].trim_end())
}

/// A call's presentation: the tool name as the title and `primary` as its
/// byte-bounded display argument, or none when `primary` is blank, as for a
/// tool that takes no arguments: a header then shows the title alone.
#[must_use]
pub fn tool_presentation(name: &str, primary: &str) -> PreparedPresentation {
    let argument = truncate_utf8(primary.trim(), BoundedDisplayText::MAX_BYTES);
    PreparedPresentation::new(
        safe_display(name),
        (!argument.is_empty())
            .then(|| BoundedDisplayText::new(argument).expect("byte-bounded display argument")),
    )
}

fn safe_display(value: &str) -> SafeDisplayText {
    let mut output = String::new();
    for character in value.chars() {
        let character = if character.is_control() {
            ' '
        } else {
            character
        };
        if output.len() + character.len_utf8() > SafeDisplayText::MAX_BYTES {
            break;
        }
        output.push(character);
    }
    if output.is_empty() {
        output.push_str("unavailable");
    }
    SafeDisplayText::new(output).expect("sanitized display text")
}

fn truncate_utf8(value: &str, maximum: usize) -> String {
    if value.len() <= maximum {
        return value.to_owned();
    }
    let mut end = maximum;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::BoundedDisplayText;

    use super::{ToolConcurrency, ToolSpec, run_title, tool_presentation};

    #[test]
    fn a_long_command_is_cut_inside_the_titles_quote() {
        let bound = cookie_agent_protocol::SafeDisplayText::MAX_BYTES;
        assert_eq!(run_title("ls -la"), "Run `ls -la`");
        // Multi-byte characters around the cut stay whole.
        let command = "é".repeat(bound);
        let title = run_title(&command);
        assert!(title.len() <= bound, "{}", title.len());
        assert!(title.ends_with('`') && title.matches('`').count() == 2);
        let shown = title
            .trim_start_matches("Run `")
            .trim_end_matches('`')
            .trim_end_matches('…');
        assert!(command.starts_with(shown) && !shown.is_empty());
    }

    #[test]
    fn tool_concurrency_defaults_to_exclusive_when_omitted() {
        let spec: ToolSpec = serde_json::from_value(serde_json::json!({
            "name":"external_tool",
            "permission_name":"external",
            "description":"External tool",
            "parameters":{"type":"object"}
        }))
        .expect("tool spec without concurrency");
        assert_eq!(spec.concurrency, ToolConcurrency::Exclusive);
    }

    #[test]
    fn a_blank_argument_is_no_argument() {
        // A tool that takes none, such as list_runtimes, shows its title
        // alone, not a placeholder word after it.
        for blank in ["", "   ", "  \n\t "] {
            assert!(
                tool_presentation("List runtimes", blank)
                    .primary_argument
                    .is_none()
            );
        }
    }

    #[test]
    fn presentation_byte_caps_arguments_and_preserves_controls() {
        let presentation = tool_presentation("bash", "cat secret.txt; TOKEN=visible\u{1b}");
        assert_eq!(presentation.title.as_str(), "bash");
        let argument = presentation.primary_argument.unwrap();
        assert_eq!(argument.as_str(), "cat secret.txt; TOKEN=visible\u{1b}");

        let oversized = "x".repeat(BoundedDisplayText::MAX_BYTES + 8);
        let argument = tool_presentation("bash", &oversized)
            .primary_argument
            .unwrap();
        assert_eq!(argument.as_str().len(), BoundedDisplayText::MAX_BYTES);

        // Three-byte graphemes do not divide the cap evenly: the cut stays on a
        // character boundary rather than yielding an invalid UTF-8 prefix.
        let multibyte = "→".repeat(BoundedDisplayText::MAX_BYTES);
        let argument = tool_presentation("bash", &multibyte)
            .primary_argument
            .unwrap();
        assert_eq!(
            argument.as_str(),
            "→".repeat(BoundedDisplayText::MAX_BYTES / 3)
        );

        assert!(
            tool_presentation("bash", "  \n\t ")
                .primary_argument
                .is_none()
        );
    }
}
