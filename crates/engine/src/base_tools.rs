//! The base layer: tools the daemon implements for its own orchestration
//! (delegation, messaging, skills, goals, `read_artifact`,
//! `stop_background`). The engine
//! registers them itself when it opens; they have no workspace.

use std::sync::Arc;

use cookie_agent_runtime_api::authoring::{
    parse_args, parse_args_strict, prepared_operation, prepared_resource, safe_title, schema,
    strict_schema,
};

use crate::{Engine, EngineError, ToolLayer, ToolProvider, ToolSpec};

pub(crate) mod delegate;
mod goal;
mod list_background;
pub(crate) mod loader;
mod message;
mod read_artifact;
mod skill;
mod stop_background;

use delegate::DelegateToolProvider;
use goal::GoalTools;
pub(crate) use goal::{PROVIDER_ID as GOAL_PROVIDER_ID, goal_prompt_json, goal_start_text};
use list_background::ListBackgroundTool;
pub(crate) use list_background::TOOL_NAME as LIST_BACKGROUND_TOOL;
use loader::LoaderTools;
use message::MessageToolProvider;
use read_artifact::ReadArtifactTool;
pub(crate) use read_artifact::{TOOL_NAME as READ_ARTIFACT, work_on_it_elsewhere};
use skill::SkillTool;
use stop_background::StopBackgroundTool;
pub(crate) use stop_background::TOOL_NAME as STOP_BACKGROUND_TOOL;
/// The provider of the loader tools.
pub(crate) const LOADER_PROVIDER_ID: &str = "builtin.loader";
/// The `skill` tool's provider.
pub(crate) const SKILL_PROVIDER_ID: &str = "builtin.skill";

fn tool_error(error: impl std::fmt::Display) -> crate::ToolError {
    crate::ToolError::execution(error.to_string())
}

/// How clients show a call of a base tool: `title`, `hint`, `primary` beside
/// the title, and the call's arguments as `entries`.
pub(crate) fn base_presentation(
    title: &str,
    hint: &str,
    primary: &str,
    entries: Vec<(&str, String)>,
) -> cookie_agent_protocol::PreparedPresentation {
    let presentation = cookie_agent_runtime_api::tool_presentation(title, primary).with_hint(hint);
    if entries.is_empty() {
        presentation
    } else {
        presentation.with_arguments([cookie_agent_protocol::DisplayBlock::key_value(entries)])
    }
}

/// The longest text a base tool's `markdown` result holds before the display
/// budget cuts it.
const MAX_MARKDOWN_DISPLAY_BYTES: usize = 48 * 1024;

/// `text` as a result's `markdown` display.
pub(crate) fn markdown_display(
    text: &str,
) -> Vec<cookie_agent_protocol::Open<cookie_agent_protocol::DisplayBlock>> {
    if text.is_empty() {
        return Vec::new();
    }
    let (head, omitted_lines) =
        cookie_agent_runtime_api::text_head(text, MAX_MARKDOWN_DISPLAY_BYTES);
    cookie_agent_protocol::fit_result_display(vec![cookie_agent_protocol::Open::Known(
        cookie_agent_protocol::DisplayBlock::Markdown {
            text: head.to_owned(),
            omitted_lines,
        },
    )])
}

impl Engine {
    /// Registers the base layer's providers, in composition order.
    pub(crate) fn register_base_layer(&self) -> Result<(), EngineError> {
        let providers: [Arc<dyn ToolProvider>; 8] = [
            Arc::new(DelegateToolProvider::new(self.clone())),
            Arc::new(MessageToolProvider::new(self.clone())),
            Arc::new(SkillTool::new(self.clone())),
            Arc::new(ReadArtifactTool::new(self.clone())),
            Arc::new(GoalTools::new(self.clone())),
            Arc::new(ListBackgroundTool::new(self.clone())),
            Arc::new(StopBackgroundTool::new(self.clone())),
            Arc::new(LoaderTools::new(self.clone())),
        ];
        for provider in providers {
            self.try_register_tool_provider(ToolLayer::Base, provider)?;
        }
        Ok(())
    }
}

/// Names of every base-layer tool. A runtime tool never takes one: it is
/// published as `<attachment>_<name>` instead, even while the base tool is
/// not offered.
pub(crate) fn reserved_tool_names() -> &'static std::collections::HashSet<String> {
    static NAMES: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        base_layer_tool_specs("reserved")
            .into_iter()
            .map(|spec| spec.name)
            .collect()
    })
}

/// Every base-layer tool as the engine publishes it, for the tool reference.
/// `delegate_subagent` lists `delegate_target` as its only subagent and
/// shows `capabilities` as a root with `global` and a workspace sees it.
#[must_use]
pub fn base_layer_tool_specs(delegate_target: &str) -> Vec<ToolSpec> {
    let mut specs = vec![SkillTool::spec()];
    specs.extend(DelegateToolProvider::specs(
        &[delegate_target],
        crate::runtime::delegation::runtimes::CapabilitiesParam::Optional,
    ));
    specs.push(MessageToolProvider::spec());
    specs.push(GoalTools::get_spec());
    specs.push(GoalTools::set_spec());
    specs.push(GoalTools::update_spec());
    specs.push(ReadArtifactTool::spec());
    specs.push(ListBackgroundTool::spec());
    specs.push(StopBackgroundTool::spec());
    specs.push(LoaderTools::search_spec());
    specs.push(LoaderTools::call_spec());
    specs
}

/// The engine's built-in tool groups with the tools each announces, for
/// the tool reference (deferred tools in cookie, section 7.1). The coding
/// runtime's group is its own crate's.
#[must_use]
pub fn builtin_tool_groups(
    delegate_target: &str,
) -> Vec<(cookie_agent_runtime_api::ToolGroup, Vec<String>)> {
    let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|spec| spec.name).collect();
    vec![
        (
            DelegateToolProvider::GROUP,
            names(DelegateToolProvider::specs(
                &[delegate_target],
                crate::runtime::delegation::runtimes::CapabilitiesParam::Optional,
            )),
        ),
        (
            MessageToolProvider::GROUP,
            names(vec![MessageToolProvider::spec()]),
        ),
        (SkillTool::GROUP, names(vec![SkillTool::spec()])),
        (
            GoalTools::GROUP,
            names(vec![
                GoalTools::get_spec(),
                GoalTools::set_spec(),
                GoalTools::update_spec(),
            ]),
        ),
        (
            ReadArtifactTool::GROUP,
            names(vec![ReadArtifactTool::spec()]),
        ),
        (
            StopBackgroundTool::GROUP,
            names(vec![ListBackgroundTool::spec(), StopBackgroundTool::spec()]),
        ),
        (
            crate::memory_tools::MemoryTools::GROUP,
            names(crate::memory_tools::memory_tool_specs()),
        ),
        (
            crate::runtimes_tool::RuntimesTool::GROUP,
            names(vec![crate::runtimes_tool::runtimes_tool_spec()]),
        ),
        (
            crate::machines_tool::MachinesTool::GROUP,
            names(crate::machines_tool::machines_tool_specs()),
        ),
        (
            crate::agents_tool::AgentsTool::GROUP,
            names(vec![crate::agents_tool::agents_tool_spec()]),
        ),
        (
            crate::cron_tools::CronTools::GROUP,
            names(crate::cron_tools::cron_tool_specs()),
        ),
        (
            crate::webhook_tools::WebhookTools::GROUP,
            names(crate::webhook_tools::webhook_tool_specs()),
        ),
        (
            crate::asset_tools::AssetTools::GROUP,
            names(crate::asset_tools::asset_tool_specs()),
        ),
        (
            crate::forward_tools::ForwardTools::GROUP,
            names(crate::forward_tools::forward_tool_specs()),
        ),
    ]
}

#[cfg(test)]
fn test_turn_context() -> Arc<crate::TurnAgentContext> {
    Arc::new(crate::TurnAgentContext {
        agent: cookie_agent_protocol::AgentId::new("test").expect("test agent ID"),
        model: "test/model".parse().expect("test model key"),
        adapter: cookie_agent_protocol::AdaptorId::OPENAI_CHAT,
        input_media: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use crate::{ToolProvider, ToolResultTruncationPolicy};

    use super::{DelegateToolProvider, GoalTools, SkillTool};

    #[test]
    fn static_permission_names_cover_every_base_tool() {
        assert_eq!(SkillTool::get_permission_name("skill").unwrap(), None);
        assert_eq!(GoalTools::get_permission_name("goal_read").unwrap(), None);
        assert_eq!(GoalTools::get_permission_name("goal_create").unwrap(), None);
        assert_eq!(GoalTools::get_permission_name("goal_update").unwrap(), None);
        assert_eq!(
            DelegateToolProvider::get_permission_name("delegate_subagent").unwrap(),
            Some("subagent")
        );
        assert_eq!(
            DelegateToolProvider::get_permission_name("read_subagent_result").unwrap(),
            None
        );
    }

    #[test]
    fn subagent_results_declare_truncation_opt_out() {
        assert_eq!(
            super::delegate::result_truncation_policy("read_subagent_result"),
            ToolResultTruncationPolicy::OptOut
        );
    }
}
