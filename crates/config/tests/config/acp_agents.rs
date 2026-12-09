//! ACP agents in the configuration (`docs/site/specs/acp-agents.md`
//! sections 3, 4, and 11): `[runtimes.*.acp.agents.*]`, `[acp]`, and the
//! agent document's `acp` block.

use std::fs;

use cookie_agent_config::{AcpSteeringMode, ConfigError, load_from_user_root};
use cookie_agent_identity::{AgentId, RuntimeId};

fn root(config: &str, documents: &[(&str, &str)]) -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("config.toml"), config).expect("config");
    let agents = directory.path().join("agents");
    fs::create_dir(&agents).expect("agents");
    for (name, text) in documents {
        fs::write(agents.join(name), text).expect("document");
    }
    directory
}

fn load(
    config: &str,
    documents: &[(&str, &str)],
) -> Result<cookie_agent_config::LoadedConfiguration, ConfigError> {
    let directory = root(config, documents);
    load_from_user_root(Some(directory.path()))
}

fn rejected(config: &str, documents: &[(&str, &str)]) -> String {
    load(config, documents).expect_err(config).to_string()
}

#[test]
fn agents_parse_on_local_and_on_a_template() {
    let loaded = load(
        r#"
[runtimes.local.acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code"

[runtimes.labpc]
command = ["ssh", "labpc", "cookie", "runtime", "serve", "--stdio"]

[runtimes.labpc.acp.agents.codex]
command = ["npx", "-y", "@agentclientprotocol/codex-acp"]
env = { CODEX_HOME = "/home/ada/.codex" }
enabled = false
"#,
        &[],
    )
    .expect("agents");
    let local = &loaded.runtimes[&RuntimeId::new("local").unwrap()].acp_agents
        [&AgentId::new("claude").unwrap()];
    assert_eq!(
        local.command,
        ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
    );
    assert_eq!(local.description, "Claude Code");
    assert!(local.enabled);
    assert!(local.env.is_empty());
    let codex = &loaded.runtimes[&RuntimeId::new("labpc").unwrap()].acp_agents
        [&AgentId::new("codex").unwrap()];
    assert_eq!(codex.env["CODEX_HOME"], "/home/ada/.codex");
    assert!(!codex.enabled);
    assert_eq!(codex.description, "");
}

#[test]
fn an_agent_refuses_unknown_and_malformed_fields() {
    for (table, expected) in [
        ("command = [\"x\"]\nmodel = \"gpt\"\n", "unknown field"),
        ("command = []\n", "nonempty"),
        ("command = [\"\"]\n", "name a program"),
        ("command = \"x\"\n", "malformed"),
        (
            "command = [\"x\"]\nenv = { \"A=B\" = \"c\" }\n",
            "environment variable",
        ),
        (
            "command = [\"x\"]\ndescription = \"line\\nbreak\"\n",
            "description",
        ),
        ("command = [\"x\"]\nenabled = \"yes\"\n", "malformed"),
    ] {
        let error = rejected(&format!("[runtimes.local.acp.agents.claude]\n{table}"), &[]);
        assert!(error.contains(expected), "{table}: {error}");
    }
    let error = rejected("[runtimes.local.acp]\nagent = {}\n", &[]);
    assert!(error.contains("unknown field"), "{error}");
}

#[test]
fn agents_every_runtime_offers_parse_under_acp_and_are_checked_alike() {
    let loaded = load(
        r#"
[acp]
idle_shutdown_ms = 1000

[acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code"
"#,
        &[],
    )
    .expect("shared agents");
    let claude = &loaded.runtime.acp.agents[&AgentId::new("claude").unwrap()];
    assert_eq!(claude.command[0], "npx");
    assert_eq!(claude.description, "Claude Code");
    assert!(claude.enabled);
    for (table, expected) in [
        (
            "[acp.agents.claude]
command = []
",
            "nonempty",
        ),
        (
            "[acp.agents.claude]
command = [\"x\"]
model = \"m\"
",
            "unknown field",
        ),
        (
            "[acp.agents.Claude]
command = [\"x\"]
",
            "agent IDs are lowercase",
        ),
    ] {
        let error = rejected(table, &[]);
        assert!(error.contains(expected), "{table}: {error}");
    }
}

#[test]
fn agent_keys_follow_the_agent_id_grammar() {
    for key in ["Claude", "claude_code", "-claude", "claude--code"] {
        let error = rejected(
            &format!("[runtimes.local.acp.agents.\"{key}\"]\ncommand = [\"x\"]\n"),
            &[],
        );
        assert!(error.contains("agent IDs are lowercase"), "{key}: {error}");
    }
    load(
        "[runtimes.local.acp.agents.claude-code-2]\ncommand = [\"x\"]\n",
        &[],
    )
    .expect("a hyphenated key");
}

#[test]
fn runtimes_may_declare_the_same_agent_and_a_daemon_document_may_share_its_id() {
    // Every runtime that declares `codex` offers the one agent `codex`.
    let loaded = load(
        r#"
[runtimes.lab_pc]
command = ["x"]
[runtimes.lab_pc.acp.agents.codex]
command = ["x"]

[runtimes.lab]
command = ["x"]
[runtimes.lab.acp.agents.codex]
command = ["y"]
"#,
        &[],
    )
    .expect("two runtimes declaring one agent");
    assert_eq!(loaded.runtimes.len(), 2);
    // A daemon document without an `acp` block keeps its ID; the engine
    // ignores the declaration and says so in the configuration status.
    let daemon = "---\ndescription: A daemon agent\nmode: primary\nmodels: [{ model: \"openai/gpt\" }]\n---\nHello.\n";
    load(
        "[runtimes.local.acp.agents.claude]\ncommand = [\"x\"]\n",
        &[("claude.md", daemon)],
    )
    .expect("a declaration that a daemon document shadows");
}

#[test]
fn an_acp_document_may_have_an_empty_body() {
    let document = "---\ndescription: Codex on labpc\nmode: all\nacp:\n  mode: auto\n  config: { model: gpt-5 }\ntool_groups:\n  coding: off\n  \"mcp:exa\": deferred\npermissions:\n  bash: { \"git *\": allow }\n---\n";
    let loaded = load(
        "[runtimes.local.acp.agents.claude]\ncommand = [\"x\"]\n",
        &[("local-claude.md", document)],
    )
    .expect("an ACP document");
    let settings = loaded.agents[&AgentId::new("local-claude").unwrap()]
        .frontmatter
        .acp
        .clone()
        .expect("its acp block");
    assert_eq!(settings.mode.as_deref(), Some("auto"));
    assert_eq!(settings.config["model"], "gpt-5");
    let exposure = &loaded.agents[&AgentId::new("local-claude").unwrap()]
        .frontmatter
        .exposure;
    assert_eq!(
        exposure
            .tool_groups
            .iter()
            .map(|rule| (rule.selector.to_string(), rule.state))
            .collect::<Vec<_>>(),
        [
            (
                "coding".to_owned(),
                cookie_agent_protocol::ToolGroupState::Off
            ),
            (
                "mcp:exa".to_owned(),
                cookie_agent_protocol::ToolGroupState::Deferred
            ),
        ]
    );
    assert!(
        loaded.agents[&AgentId::new("local-claude").unwrap()]
            .body
            .is_empty()
    );

    for (frontmatter, field) in [
        ("agent_md: true\nacp: {}\n", "agent_md"),
        ("acp: { mode: \"\" }\n", "acp"),
        ("acp: { hide_tools: [webfetch] }\n", "acp.hide_tools"),
        ("acp: {}\ntool_groups: { artifacts: off }\n", "tool_groups"),
        ("acp: {}\ntool_groups: { \"coding@Labpc\": off }\n", "Labpc"),
        ("acp: {}\nskills: { \"Bad Name\": off }\n", "skill name"),
        (
            "acp: {}\npermissions:\n  skill: allow\n",
            "`skill` permission",
        ),
        (
            "acp: {}\npermissions:\n  skill@labpc: deny\n",
            "`skill` permission",
        ),
    ] {
        let text = format!("---\ndescription: ACP\nmode: all\n{frontmatter}---\n");
        let error = rejected("", &[("local-claude.md", &text)]);
        assert!(error.contains(field), "{frontmatter}: {error}");
    }
    let error = rejected(
        "",
        &[(
            "local-claude.md",
            "---\ndescription: ACP\nmode: all\nacp: { models: [] }\n---\n",
        )],
    );
    assert!(error.contains("unknown field"), "{error}");
    let error = rejected(
        "",
        &[("plain.md", "---\ndescription: Plain\nmode: subagent\n---\n")],
    );
    assert!(
        error.contains("empty"),
        "a daemon agent still needs a body: {error}"
    );
}

#[test]
fn an_acp_document_names_the_declaration_it_runs() {
    let document = "---\ndescription: Reviewer\nmode: subagent\nacp:\n  agent: claude\n---\n";
    let loaded = load(
        "[runtimes.local.acp.agents.claude]\ncommand = [\"x\"]\n",
        &[("claude-review.md", document)],
    )
    .expect("a document over another declaration");
    let id = AgentId::new("claude-review").unwrap();
    let settings = loaded.agents[&id].frontmatter.acp.clone().expect("acp");
    assert_eq!(settings.agent, Some(AgentId::new("claude").unwrap()));
    assert_eq!(settings.declaration(&id).as_str(), "claude");
    // Absent, the document runs the declaration of its own ID.
    assert_eq!(
        cookie_agent_config::AcpDocumentSettings::default()
            .declaration(&id)
            .as_str(),
        "claude-review"
    );
    // A declaration nobody makes still loads: the engine reports it.
    load("", &[("claude-review.md", document)]).expect("an undeclared agent");
    // Not an agent ID, and not a string.
    for value in ["Claude", "claude_code", "-claude", "\"\"", "[claude]"] {
        let text = format!("---\ndescription: ACP\nmode: all\nacp:\n  agent: {value}\n---\n");
        let error = rejected("", &[("review.md", &text)]);
        assert!(error.contains("review"), "{value}: {error}");
    }
    let longest = "a".repeat(64);
    let text = format!("---\ndescription: ACP\nmode: all\nacp:\n  agent: {longest}\n---\n");
    load("", &[("review.md", &text)]).expect("a 64-byte ID");
    let text = format!("---\ndescription: ACP\nmode: all\nacp:\n  agent: {longest}a\n---\n");
    rejected("", &[("review.md", &text)]);
}

#[test]
fn the_idle_shutdown_is_positive() {
    let loaded = load("[acp]\nidle_shutdown_ms = 1\n", &[]).expect("acp table");
    assert_eq!(loaded.runtime.acp.idle_shutdown_ms, 1);
    let error = rejected("[acp]\nidle_shutdown_ms = 0\n", &[]);
    assert!(
        error.contains("acp.idle_shutdown_ms must be positive"),
        "{error}"
    );
    let error = rejected("[acp]\nidle = 5\n", &[]);
    assert!(error.contains("unknown field"), "{error}");
}

#[test]
fn adapter_steering_overrides_are_optional_and_strict() {
    let default = load("", &[]).expect("default configuration");
    assert!(default.runtime.acp.steering.is_empty());
    let configured = load(
        r#"
[acp.steering]
"example-acp" = "after_tools"
"@agentclientprotocol/claude-agent-acp" = "adapter"
"#,
        &[],
    )
    .expect("steering overrides");
    assert_eq!(
        configured.runtime.acp.steering["example-acp"],
        AcpSteeringMode::AfterTools
    );
    assert_eq!(
        configured.runtime.acp.steering["@agentclientprotocol/claude-agent-acp"],
        AcpSteeringMode::Adapter
    );
    assert!(matches!(
        load("[acp.steering]\nexample-acp = 'now'\n", &[]),
        Err(ConfigError::Toml(_))
    ));
    let error = rejected("[acp.steering]\n' ' = 'after_tools'\n", &[]);
    assert!(error.contains("acp.steering keys"), "{error}");
}

#[test]
fn the_global_runtime_hosts_no_agents() {
    let error = rejected(
        "[runtimes.global.acp.agents.claude]\ncommand = [\"x\"]\n",
        &[],
    );
    assert!(error.contains("global"), "{error}");
}

fn acp_models(models: &str) -> Result<Vec<cookie_agent_config::AcpModelChoice>, String> {
    let document =
        format!("---\ndescription: Claude\nmode: all\nmodels: {models}\nacp: {{}}\n---\n");
    load(
        "[runtimes.local.acp.agents.claude]\ncommand = [\"x\"]\n",
        &[("claude.md", &document)],
    )
    .map(|loaded| {
        let document = &loaded.agents[&AgentId::new("claude").unwrap()];
        assert!(document.frontmatter.models.is_empty());
        document.frontmatter.acp.clone().expect("acp").models
    })
    .map_err(|error| error.to_string())
}

#[test]
fn an_acp_documents_models_name_the_agents_own_values() {
    let choice = |model: &str, variant: Option<&str>| cookie_agent_config::AcpModelChoice {
        model: model.to_owned(),
        variant: variant.map(str::to_owned),
    };
    // The agent's own values, with no provider: a mapping, a null variant,
    // and a plain string.
    assert_eq!(
        acp_models("[{ model: opus, variant: high }, { model: sonnet, variant: null }, haiku]")
            .unwrap(),
        [
            choice("opus", Some("high")),
            choice("sonnet", None),
            choice("haiku", None),
        ]
    );
    // A variable loads, kept for the engine's diagnostic.
    let models = acp_models("[\"${default_model}\", opus]").unwrap();
    assert_eq!(models[0].variable(), Some("${default_model}"));
    assert_eq!(models[1].variable(), None);

    for (models, needle) in [
        (
            "[{ model: opus, cache: { anthropic: {} } }]",
            "unknown field `cache`",
        ),
        ("[{ model: opus, effort: high }]", "unknown field `effort`"),
        ("[opus, opus]", "models"),
        ("[\"\"]", "models"),
        ("[{ model: opus, variant: \"\" }]", "models"),
        ("opus", "malformed"),
    ] {
        let error = acp_models(models).expect_err(models);
        assert!(error.contains(needle), "{models}: {error}");
    }
    let long = format!(
        "[{}]",
        (0..257)
            .map(|n| format!("m{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    assert!(acp_models(&long).is_err());
    assert_eq!(
        acp_models(&format!(
            "[{}]",
            (0..256)
                .map(|n| format!("m{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .unwrap()
        .len(),
        256
    );
}

#[test]
fn a_document_without_an_acp_block_still_names_cookies_model_keys() {
    let error = rejected(
        "",
        &[(
            "plain.md",
            "---\ndescription: Plain\nmode: subagent\nmodels: [opus]\nacp: null\n---\nBody\n",
        )],
    );
    assert!(error.contains("malformed"), "{error}");
}
