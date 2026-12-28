//! Which brand mark (`brand_marks.rs`) an ACP agent, a model provider, or a
//! model shows in place of a generic icon. An ID is matched by its whole
//! words, a word's version digits aside (`qwen3.5-plus` has `qwen`), so
//! `my-openai-proxy` is OpenAI's and `geminiature` is nobody's. No match
//! gives `None`, and the generic icon stays.

use cookie_agent_client_state::acp;
use cookie_agent_protocol::{AcpConfigOption, AgentDescriptor, ModelKey, ModelSelection};

use crate::{brand_marks as marks, icons::Icon};

/// The names that stand for a mark; the first entry that matches wins.
type Table = [(&'static [&'static str], Icon)];

static AGENTS: &Table = &[
    (&["claude"], &marks::CLAUDE_CODE),
    (&["codex"], &marks::CODEX),
    (&["agy", "antigravity"], &marks::ANTIGRAVITY),
    (&["gemini"], &marks::GEMINI),
    (&["copilot"], &marks::GITHUB_COPILOT),
    (&["cursor"], &marks::CURSOR),
    (&["opencode"], &marks::OPENCODE),
    (&["kimi"], &marks::KIMI),
    (&["qwen"], &marks::QWEN),
    (&["grok"], &marks::GROK),
    (&["mistral"], &marks::MISTRAL),
];

static PROVIDERS: &Table = &[
    (&["anthropic"], &marks::ANTHROPIC),
    (&["openai", "chatgpt"], &marks::OPENAI),
    (&["google", "gemini"], &marks::GEMINI),
    (&["openrouter"], &marks::OPENROUTER),
    (&["lmstudio"], &marks::LM_STUDIO),
    (&["ollama"], &marks::OLLAMA),
    (&["copilot"], &marks::GITHUB_COPILOT),
    (&["opencode"], &marks::OPENCODE),
    (&["kimi", "moonshot", "moonshotai"], &marks::KIMI),
    (&["deepseek"], &marks::DEEPSEEK),
    (&["alibaba", "qwen"], &marks::QWEN),
    (&["zai", "zhipuai"], &marks::ZAI),
    (&["minimax"], &marks::MINIMAX),
    (&["mistral"], &marks::MISTRAL),
    (&["xai"], &marks::GROK),
];

static MODELS: &Table = &[
    (
        &["claude", "opus", "sonnet", "haiku", "fable"],
        &marks::CLAUDE,
    ),
    (
        &["gpt", "chatgpt", "codex", "o1", "o3", "o4"],
        &marks::OPENAI,
    ),
    (&["gemini", "gemma"], &marks::GEMINI),
    (&["deepseek"], &marks::DEEPSEEK),
    (&["kimi"], &marks::KIMI),
    (&["qwen", "qwq"], &marks::QWEN),
    (&["glm"], &marks::ZAI),
    (&["grok"], &marks::GROK),
    (&["minimax"], &marks::MINIMAX),
    (
        &[
            "mistral",
            "mixtral",
            "ministral",
            "magistral",
            "codestral",
            "devstral",
            "pixtral",
        ],
        &marks::MISTRAL,
    ),
];

fn find(table: &Table, id: &str) -> Option<Icon> {
    let id = id.to_ascii_lowercase();
    let words = id
        .split(|character: char| !character.is_ascii_alphanumeric())
        .flat_map(|word| [word, word.trim_end_matches(|c: char| c.is_ascii_digit())])
        .collect::<Vec<_>>();
    table
        .iter()
        .find(|(names, _)| names.iter().any(|name| words.contains(name)))
        .map(|(_, mark)| *mark)
}

/// An ACP agent's mark, by the ID of the agent or of its declaration. The
/// caller knows it is one: a cookie agent named `claude` has no mark.
pub fn acp_agent(id: &str) -> Option<Icon> {
    find(AGENTS, id)
}

/// `agent`'s mark, by the declaration it runs, else by its own ID; `None`
/// for one of cookie's own agents.
pub fn agent(agent: &AgentDescriptor) -> Option<Icon> {
    let runtime = agent.runtimes.first()?;
    acp_agent(runtime.agent.as_str()).or_else(|| acp_agent(agent.id.as_str()))
}

/// The mark of the ACP agent a session started with (`acp/<agent>`);
/// `None` when it started with one of cookie's own.
pub fn session_agent(selection: &ModelSelection) -> Option<Icon> {
    acp::is_acp_model(selection)
        .then(|| acp_agent(selection.model.model_id().as_str()))
        .flatten()
}

/// A provider's mark.
pub fn provider(id: &str) -> Option<Icon> {
    find(PROVIDERS, id)
}

/// A model's mark: its family's, wherever it is served from, else its
/// provider's; an ACP agent's stand-in model has the agent's.
pub fn model(selection: &ModelSelection) -> Option<Icon> {
    if acp::is_acp_model(selection) {
        return session_agent(selection);
    }
    let key: &ModelKey = &selection.model;
    find(MODELS, key.model_id().as_str()).or_else(|| provider(key.provider_id().as_str()))
}

/// The mark of the model an ACP agent's options have chosen, by its value,
/// name, or description (Claude Code's `default` says which model it is).
pub fn acp_model(options: &[AcpConfigOption]) -> Option<Icon> {
    let option = acp::model_option(options)?;
    find(MODELS, &option.current_value).or_else(|| {
        let value = option
            .values
            .iter()
            .find(|value| value.value == option.current_value)?;
        find(MODELS, &value.name).or_else(|| find(MODELS, value.description.as_deref()?))
    })
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{AgentDescriptor, ModelSelection};

    use super::{acp_agent, agent, marks, model, provider, session_agent};

    fn descriptor(id: &str, declaration: Option<&str>) -> AgentDescriptor {
        let runtimes = declaration
            .map(|agent| {
                serde_json::json!({ "runtime_id": "local", "agent": agent, "available": true })
            })
            .into_iter()
            .collect::<Vec<_>>();
        serde_json::from_value(serde_json::json!({
            "id": id, "description": "An agent", "mode": "subagent", "enabled": true,
            "runnable_as_root": false, "resolved_fallback": [], "delegation_targets": [],
            "runtimes": runtimes,
        }))
        .expect("agent")
    }

    fn selection(model: &str) -> ModelSelection {
        ModelSelection {
            model: model.parse().expect("model key"),
            variant: None,
        }
    }

    #[test]
    fn an_agent_has_a_mark_only_when_it_runs_over_acp() {
        assert_eq!(agent(&descriptor("claude", None)), None);
        assert_eq!(
            agent(&descriptor("claude", Some("claude"))),
            Some(&marks::CLAUDE_CODE)
        );
        // The declaration it runs says more than what it is called.
        assert_eq!(
            agent(&descriptor("claude-like", Some("codex"))),
            Some(&marks::CODEX)
        );
        assert_eq!(
            agent(&descriptor("codex-review", Some("work"))),
            Some(&marks::CODEX)
        );
        assert_eq!(acp_agent("agy"), Some(&marks::ANTIGRAVITY));

        assert_eq!(
            session_agent(&selection("acp/claude-review")),
            Some(&marks::CLAUDE_CODE)
        );
        assert_eq!(session_agent(&selection("anthropic/claude-opus-5")), None);
    }

    #[test]
    fn a_models_family_comes_before_its_provider() {
        for (key, mark) in [
            ("openrouter/anthropic/claude-opus-5", Some(&marks::CLAUDE)),
            ("openrouter/some-lab/model", Some(&marks::OPENROUTER)),
            ("chatgpt/gpt-5", Some(&marks::OPENAI)),
            ("openai/o3-mini", Some(&marks::OPENAI)),
            ("custom.lab/qwen3.5-plus", Some(&marks::QWEN)),
            ("custom.lab/house-model", None),
            ("acp/codex", Some(&marks::CODEX)),
            ("acp/reviewer", None),
        ] {
            assert_eq!(model(&selection(key)), mark, "{key}");
        }
    }

    #[test]
    fn ids_match_by_whole_words() {
        assert_eq!(provider("chatgpt"), Some(&marks::OPENAI));
        assert_eq!(provider("kimi-for-coding"), Some(&marks::KIMI));
        assert_eq!(provider("moonshotai-cn"), Some(&marks::KIMI));
        assert_eq!(provider("google-vertex-anthropic"), Some(&marks::ANTHROPIC));
        assert_eq!(provider("My-OpenAI-proxy"), Some(&marks::OPENAI));
        assert_eq!(provider("notopenai"), None);
        assert_eq!(acp_agent("claudette"), None);
        assert_eq!(acp_agent("geminiature"), None);
    }
}
