use std::fs;

use cookie_agent_config::{ConfigError, load_from_user_root};
use tempfile::TempDir;

fn load(text: &str) -> Result<cookie_agent_config::LoadedConfiguration, ConfigError> {
    let directory = TempDir::new().unwrap();
    fs::write(directory.path().join("config.toml"), text).unwrap();
    load_from_user_root(Some(directory.path()))
}

#[test]
fn agent_md_can_be_disabled_and_rejects_unknown_fields() {
    let configured = load("[agent_md]\nenabled = false\n").unwrap();
    assert!(!configured.runtime.agent_md.enabled);

    assert!(matches!(
        load("[agent_md]\nunknown = true\n"),
        Err(ConfigError::Toml(_))
    ));
    assert!(matches!(
        load("[agent_md]\nmax_bytes = 17\n"),
        Err(ConfigError::Toml(_))
    ));
}

fn load_agent(mode: &str, agent_md: Option<&str>) -> Result<Option<bool>, ConfigError> {
    let directory = TempDir::new().unwrap();
    fs::write(directory.path().join("config.toml"), "").unwrap();
    let agents = directory.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    let knob = agent_md.map_or_else(String::new, |value| format!("agent_md: {value}\n"));
    fs::write(
        agents.join("worker.md"),
        format!(
            "---\ndescription: Worker\nmode: {mode}\nenabled: true\nmodels: [{{ model: \"custom.test/model\" }}]\n{knob}permissions: {{}}\n---\nWork.\n"
        ),
    )
    .unwrap();
    let loaded = load_from_user_root(Some(directory.path()))?;
    Ok(loaded
        .agents
        .get(&cookie_agent_identity::AgentId::new("worker").unwrap())
        .unwrap()
        .frontmatter
        .agent_md)
}

#[test]
fn agent_document_agent_md_defaults_to_global_and_accepts_booleans() {
    assert_eq!(load_agent("primary", None).unwrap(), None);
    assert_eq!(load_agent("primary", Some("false")).unwrap(), Some(false));
    assert_eq!(load_agent("all", Some("true")).unwrap(), Some(true));
}

#[test]
fn agent_document_agent_md_is_strict() {
    assert!(matches!(
        load_agent("primary", Some("\"no\"")),
        Err(ConfigError::AgentDocument { .. })
    ));
    assert!(matches!(
        load_agent("primary", Some("{ enabled: false }")),
        Err(ConfigError::AgentDocument { .. })
    ));
    // Only root runs load AGENTS.md; agents that cannot be roots reject it.
    for mode in ["subagent", "internal"] {
        assert!(matches!(
            load_agent(mode, Some("false")),
            Err(ConfigError::AgentField {
                field: "agent_md",
                ..
            })
        ));
    }
}

#[test]
fn agent_md_is_reserved_only_at_the_shared_and_preset_levels() {
    let directory = TempDir::new().unwrap();
    let agents = directory.path().join("agents");
    let preset = agents.join("python");
    fs::create_dir_all(&preset).unwrap();
    // The parser does not read instructions; even invalid UTF-8 here is
    // a runtime context diagnostic, not an authored-document parse error.
    for root in [&agents, &preset] {
        fs::write(root.join("AGENTS.md"), [0xff]).unwrap();
    }
    let tree = cookie_agent_config::ConfigTree::read(Some(directory.path())).unwrap();
    assert!(tree.has_preset("python"));
    assert_eq!(tree.empty_presets().collect::<Vec<_>>(), ["python"]);
    let loaded = load_from_user_root(Some(directory.path())).unwrap();
    assert!(loaded.runtime.agent_md.enabled);
    fs::write(preset.join("OTHER.md"), "plain text").unwrap();
    assert!(matches!(
        load_from_user_root(Some(directory.path())),
        Err(ConfigError::AgentFilename(_))
    ));
}

#[test]
fn deleting_a_presets_last_agent_leaves_its_instructions_and_preset() {
    use cookie_agent_config::{ConfigPath, ConfigTree};

    let directory = TempDir::new().unwrap();
    let preset = directory.path().join("agents/python");
    fs::create_dir_all(&preset).unwrap();
    fs::write(preset.join("AGENTS.md"), "plain instructions").unwrap();
    fs::write(preset.join("primary.md"), "old document").unwrap();
    let original = ConfigTree::read(Some(directory.path())).unwrap();
    let mut candidate = original.clone();
    assert!(candidate.delete(&ConfigPath::new("agents/python/primary.md").unwrap()));
    assert!(candidate.has_preset("python"));
    cookie_agent_config::write_tree(&original, &candidate).unwrap();
    assert_eq!(
        fs::read_to_string(preset.join("AGENTS.md")).unwrap(),
        "plain instructions"
    );
    assert!(!preset.join("primary.md").exists());
    assert_eq!(
        ConfigTree::read(Some(directory.path())).unwrap().revision(),
        candidate.revision()
    );
}
