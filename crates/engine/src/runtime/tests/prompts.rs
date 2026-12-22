use std::{fs, sync::Arc};

use cookie_agent_protocol::{
    ClientRunId, EventPayload, RunSelection, RunStartParams, Sha256Digest,
};

use crate::{EngineError, PromptSection};

use super::support::*;

#[tokio::test]
async fn tool_prompt_sections_are_ordered_fingerprinted_and_frozen() {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    for input in ["first prompt run", "same prompt run", "changed prompt run"] {
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                input,
                scripted_text_body("done"),
            ))
            .expect("scripted response");
    }
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let first_provider = TestPromptProvider::new(
        "test.first&local",
        vec![PromptSection {
            title: "First".into(),
            body: "First section\r\nnormalized.".into(),
        }],
    );
    let second_provider = TestPromptProvider::new(
        "test.second",
        vec![PromptSection {
            title: "Second".into(),
            body: "Second section.".into(),
        }],
    );
    fixture
        .engine
        .register_tool_provider(crate::ToolLayer::Local, Arc::new(first_provider.clone()));
    fixture
        .engine
        .register_tool_provider(crate::ToolLayer::Local, Arc::new(second_provider.clone()));
    let session = fixture.engine.create_session(selection.clone()).unwrap();

    for (index, input) in ["first prompt run", "same prompt run", "changed prompt run"]
        .into_iter()
        .enumerate()
    {
        if index == 2 {
            second_provider.replace_sections(vec![PromptSection {
                title: "Second".into(),
                body: "Changed second section.".into(),
            }]);
        }
        fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new(format!("tool-prompt-{index}")).unwrap(),
                    selection: selection.clone(),
                    content: input.into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("tool prompt run");
        wait_for_session_not_running(&fixture.engine, session.session_id).await;
    }

    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    let run_of = |index: usize| {
        projection
            .runs
            .values()
            .find(|run| run.client_run_id.as_str() == format!("tool-prompt-{index}"))
            .expect("run projection")
            .id
    };
    let snapshots = (0..3)
        .map(|index| run_prompt(&fixture.engine, session.session_id, run_of(index)))
        .collect::<Vec<_>>();
    let first_prompt = &snapshots[0].0;
    let first_position = first_prompt.find("First section\nnormalized.").unwrap();
    let second_position = first_prompt.find("Second section.").unwrap();
    assert!(first_position < second_position);
    assert!(first_prompt.contains("provider=\"test.first&amp;local\""));
    assert_eq!(snapshots[0].0, snapshots[1].0);
    assert_eq!(snapshots[0].1, snapshots[1].1);
    // The system prompt stays the previous run's until a refresh point; the
    // changed section is announced instead (frozen context spec, 6.2).
    assert_eq!(snapshots[1].1, snapshots[2].1);
    assert_eq!(
        snapshots[0].1,
        Sha256Digest::of_bytes(snapshots[0].0.as_bytes())
    );
    assert!(snapshots[0].0.contains("Second section."));
    assert!(!snapshots[0].0.contains("Changed second section."));

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("captured prompt requests");
    assert_eq!(requests.len(), 3);
    let first_request = request_body(&requests[0]).to_string();
    assert!(first_request.contains("First section\\nnormalized."));
    assert!(first_request.contains("Second section."));
    let changed_request = request_body(&requests[2]);
    assert!(
        !changed_request["system"]
            .to_string()
            .contains("Changed second section.")
    );
    assert!(
        changed_request["messages"]
            .to_string()
            .contains("Changed second section.")
    );
    fixture.engine.shutdown().await;
    let reopened = reopen_engine(&fixture);
    let replayed_first = run_prompt(&reopened, session.session_id, run_of(0));
    assert_eq!(replayed_first, snapshots[0]);
    reopened.shutdown().await;
}

#[tokio::test]
async fn tool_prompt_sections_precede_skills_and_plugin_addenda() {
    let (endpoint, captured) = scripted_model_server().await;
    // Memory stays off, so the provider's section opens the tool block.
    let primary = "---\ndescription: Prompt order agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  memory: deny\n  cron: deny\n---\nTest prompt.\n";
    let (mut fixture, selection) =
        custom_fixture_with_endpoint_primary_internal_concurrency_context_and_adaptor(
            &endpoint,
            primary,
            None,
            None,
            false,
            None,
            None,
            32_768,
            None,
            "openai-chat",
        );
    let skill_dir = fixture
        ._directory
        .path()
        .join(".cookie-agent/skills/order-skill");
    fs::create_dir_all(&skill_dir).expect("skill directory");
    write_private_test_file(
        &skill_dir.join("SKILL.md"),
        "---\nname: order-skill\ndescription: Order fixture skill\n---\nOrder skill body.\n",
    );
    fixture.config.skills =
        cookie_agent_config::load_skill_roots(None, None, &[fixture._directory.path().to_owned()])
            .expect("fixture skills");
    let capabilities = r#"{"producer_messaging":false,"subscribe_events":[],"subscribe_bus":false,"publish_bus":false,"intercept":[{"hook":"agent_before_start"}]}"#;
    reopen_with_interception_plugins(
        &mut fixture,
        vec![(
            "prompt-tail".into(),
            interception_plugin(
                "prompt-tail",
                &[
                    ("FIXTURE_CAPABILITIES", capabilities.into()),
                    (
                        "FIXTURE_AGENT_BEFORE_RESULT",
                        r#"{"append_to_system_prompt":"Plugin tail."}"#.into(),
                    ),
                ],
            ),
        )],
    )
    .await;
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestPromptProvider::new(
            "test.order",
            vec![PromptSection {
                title: "Order".into(),
                body: "Provider section.".into(),
            }],
        )),
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("tool-prompt-order").unwrap(),
                selection,
                content: "check composition order".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("ordered composition run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    let ordered = projection
        .runs
        .values()
        .find(|run| run.client_run_id.as_str() == "tool-prompt-order")
        .expect("ordered run")
        .id;
    let (prompt, fingerprint) = run_prompt(&fixture.engine, session.session_id, ordered);
    let prompt = &prompt;
    let agent = prompt.find("Test prompt.").unwrap();
    let directory = prompt
        .find("This session is attached to the following machines.")
        .unwrap();
    let provider = prompt.find("Provider section.").unwrap();
    let skills = prompt.find("- order-skill: ").unwrap();
    let plugin = prompt.find("Plugin tail.").unwrap();
    assert!(agent < directory && directory < provider && provider < skills && skills < plugin);
    // Every appended block is introduced by the markdown horizontal-rule
    // separator, so block boundaries are visible in the assembled prompt.
    assert!(prompt.contains("---\n\nThis session is attached to the following machines."));
    assert!(prompt.contains("---\n\n<tool_instructions provider=\"test.order\">"));
    assert!(prompt[provider..skills].contains("---\n\n"));
    assert!(prompt.contains("---\n\nPlugin tail."));
    assert_eq!(Sha256Digest::of_bytes(prompt.as_bytes()), fingerprint);
    with_watchdog("captured fixture completion", captured)
        .await
        .expect("captured ordered request");
    fixture.engine.shutdown().await;
}

/// With one runtime besides `global`, the system prompt gives only its
/// working directory and platform.
#[tokio::test]
async fn one_runtime_gives_the_prompt_its_working_directory() {
    let (endpoint, captured) = scripted_model_server().await;
    let fixture = synthetic_default_fixture_with_config(None, &endpoint, "").expect("engine");
    let descriptor = fixture
        .engine
        .runtime_snapshot()
        .expect("runtime")
        .snapshot
        .agents
        .into_iter()
        .find(|agent| agent.id.as_str() == "default")
        .expect("default agent");
    let selection = RunSelection {
        agent: descriptor.id,
        model: descriptor.resolved_fallback[0].clone(),
        preset: None,
        acp_runtime: None,
    };
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("working-directory").unwrap(),
                selection,
                content: "report the working directory".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("working-directory run");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    let run = projection
        .runs
        .values()
        .find(|run| run.client_run_id.as_str() == "working-directory")
        .expect("working-directory run")
        .id;
    let (prompt, fingerprint) = run_prompt(&fixture.engine, session.session_id, run);
    let cwd = fixture
        .engine
        .inner
        .runtimes
        .local_workspace_root()
        .display()
        .to_string();
    let machine = fixture
        .engine
        .runtime_machine("local")
        .expect("the daemon's machine");
    // The default agent's memory instructions, which mention runtimes
    // themselves, are the block after it.
    let (before_memory, _) = prompt
        .split_once("\n\n---\n\n<tool_instructions provider=\"builtin.memory\">")
        .expect("the default agent's memory section");
    // A session with `global` routes its tools by machine: the machines
    // block names the one machine, its directory, and what it offers.
    let (_, blocks) = before_memory
        .split_once("\n\n---\n\n")
        .expect("the runtimes block follows the body");
    // How to attach files follows it, with the file form: there is a
    // machine to read from.
    let (block, attachments) = blocks
        .split_once("\n\n---\n\n")
        .expect("the attachments block follows the runtimes block");
    // The no-reply block follows the attachments block.
    assert_eq!(
        attachments,
        format!(
            "{}\n\n---\n\n{}",
            crate::runtime::prompt_blocks::attachments_block(true),
            crate::runtime::prompt_blocks::NO_REPLY_PROMPT
        )
    );
    assert!(
        block.starts_with("This session is attached to the following machines."),
        "{block}"
    );
    assert!(
        block.contains(&format!(
            "<machine name=\"{machine}\" platform=\"{}\"",
            std::env::consts::OS
        )),
        "{block}"
    );
    assert!(
        block.contains(&format!(" directory=\"{cwd}\" default=\"true\">")),
        "{block}"
    );
    assert!(block.ends_with("</machine>\n</machines>"), "{block}");
    assert_eq!(Sha256Digest::of_bytes(prompt.as_bytes()), fingerprint);
    with_watchdog("captured fixture completion", captured)
        .await
        .expect("captured working-directory request");
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn invalid_tool_prompt_sections_fail_run_admission() {
    fn section(title: &str, body: String) -> PromptSection {
        PromptSection {
            title: title.into(),
            body,
        }
    }

    let cases = vec![
        (
            "section-budget",
            vec![TestPromptProvider::new(
                "builtin.test",
                vec![section("oversized", "x".repeat(8 * 1024 + 1))],
            )],
            "body exceeds 8192 bytes",
        ),
        (
            "provider-budget",
            vec![TestPromptProvider::new(
                "plugin:test",
                vec![
                    section("one", "x".repeat(6_000)),
                    section("two", "x".repeat(6_000)),
                    section("three", "x".repeat(6_000)),
                ],
            )],
            "provider bodies exceed 16384 bytes",
        ),
        (
            "total-budget",
            ["test.one", "test.two", "test.three"]
                .into_iter()
                .map(|id| {
                    TestPromptProvider::new(
                        id,
                        vec![
                            section("one", "x".repeat(6_000)),
                            section("two", "x".repeat(6_000)),
                        ],
                    )
                })
                .collect(),
            "all provider bodies exceed 32768 bytes",
        ),
        (
            "validation",
            vec![TestPromptProvider::new(
                "test.invalid",
                vec![section("control", "bad\0body".into())],
            )],
            "disallowed control character",
        ),
    ];

    for (name, providers, expected) in cases {
        let (fixture, selection) = custom_fixture_with_endpoint("http://127.0.0.1:9/v1");
        for provider in providers {
            fixture
                .engine
                .register_tool_provider(crate::ToolLayer::Local, Arc::new(provider));
        }
        let session = fixture.engine.create_session(selection.clone()).unwrap();
        let error = fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new(format!("tool-prompt-error-{name}")).unwrap(),
                    selection,
                    content: "must not reach the model".into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect_err("invalid section must reject admission");
        assert!(
            matches!(error, EngineError::ToolPrompt(_)),
            "unexpected error: {error}"
        );
        assert!(error.to_string().contains(expected), "{error}");
        assert!(
            fixture
                .engine
                .inner
                .store
                .get(session.session_id)
                .unwrap()
                .runs
                .is_empty()
        );
        fixture.engine.shutdown().await;
    }

    let primary = format!(
        "---\ndescription: Prompt limit agent\nmode: primary\nenabled: true\nmodels: [{{ model: \"custom.test/group/model\", variant: base }}]\npermissions: {{}}\n---\n{}\n",
        "x".repeat(121 * 1024)
    );
    let (fixture, selection) =
        custom_fixture_with_endpoint_and_primary_agent("http://127.0.0.1:9/v1", &primary);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestPromptProvider::new(
            "test.composed_limit",
            vec![section("maximum section", "x".repeat(8 * 1024))],
        )),
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let error = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("tool-prompt-composed-limit").unwrap(),
                selection,
                content: "must not reach the model".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect_err("composed prompt limit must reject admission");
    assert!(
        error
            .to_string()
            .contains("composed prompt exceeds 131072 bytes"),
        "{error}"
    );
    assert!(
        fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .unwrap()
            .runs
            .is_empty()
    );
    fixture.engine.shutdown().await;
}

/// The `AGENTS.md` files a new session attached to `global` and `local`
/// loads: the local attachment's entries and skips.
#[tokio::test]
async fn agent_md_user_preset_fallback_exclusion_and_diagnostics() {
    let (mut fixture, selection) = custom_fixture();
    let root = fixture._directory.path();
    let user = root.join("daemon-user");
    fixture.engine.shutdown().await;
    fixture.config.config_paths.user = Some(user.join("config.toml"));
    fixture.engine = reopen_engine(&fixture);
    let engine = &fixture.engine;
    let bare = engine
        .create_session_attached(selection.clone(), &[])
        .unwrap();
    let local = engine.create_session(selection.clone()).unwrap();
    let shared = user.join("agents/AGENTS.md");
    let preset = user.join("agents/python/AGENTS.md");
    for directory in [
        user.join("agents/python"),
        root.join(".cookie-agent/agents/python"),
        root.join("api"),
    ] {
        std::fs::create_dir_all(directory).unwrap();
    }
    write_private_test_file(&shared, "daemon user context");
    write_private_test_file(
        &root.join(".cookie-agent/agents/AGENTS.md"),
        "old shared context",
    );
    write_private_test_file(
        &root.join(".cookie-agent/agents/python/AGENTS.md"),
        "old preset context",
    );
    write_private_test_file(&root.join("api/AGENTS.md"), "nested context");
    write_private_test_file(&root.join("AGENTS.md"), "workspace context");

    for selected in [None, Some("python")] {
        let loaded = engine
            .load_agent_md(bare.session_id, selected, None)
            .await
            .unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].user && loaded[0].workspace.is_none());
        assert_eq!(
            loaded[0].entries[0].source.as_str(),
            "daemon-user:agents/AGENTS.md"
        );
        assert_eq!(loaded[0].entries[0].content, "daemon user context");
    }

    write_private_test_file(&preset, "preset rules");
    let loaded = engine
        .load_agent_md(local.session_id, Some("python"), None)
        .await
        .unwrap();
    assert_eq!(loaded.len(), 2);
    assert_eq!(
        loaded[0].entries[0].source.as_str(),
        "daemon-user:agents/python/AGENTS.md"
    );
    assert_eq!(loaded[0].entries[0].content, "preset rules");
    assert!(loaded[1].workspace.is_some());
    assert_eq!(loaded[1].entries[0].source.as_str(), "AGENTS.md");
    assert_eq!(loaded[1].entries[0].content, "workspace context");
    assert!(
        engine
            .load_agent_md(local.session_id, Some("python"), Some(false))
            .await
            .unwrap()
            .is_empty()
    );

    let max = cookie_agent_runtime_api::context::AGENT_MD_MAX_BYTES;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&preset)
        .unwrap();
    file.set_len(max).unwrap();
    let loaded = engine
        .load_agent_md(bare.session_id, Some("python"), None)
        .await
        .unwrap();
    assert_eq!(loaded[0].entries[0].byte_length, max);
    file.set_len(max + 1).unwrap();
    drop(file);
    let mut loaded = engine
        .load_agent_md(bare.session_id, Some("python"), None)
        .await
        .unwrap();
    assert_eq!(loaded.len(), 1);
    assert!(loaded[0].entries.is_empty());
    assert_eq!(loaded[0].skipped[0].byte_length, max + 1);
    let records = loaded.pop().unwrap().records(false);
    assert!(
        matches!(&records[..], [EventPayload::Diagnostic { kind, detail: Some(detail), .. }]
        if kind.as_str() == "agent_md_too_large" && detail["instruction_source"]["user"] == true)
    );

    std::fs::write(&preset, [0xff]).unwrap();
    let mut loaded = engine
        .load_agent_md(bare.session_id, Some("python"), None)
        .await
        .unwrap();
    assert_eq!(loaded.len(), 1);
    assert!(loaded[0].entries.is_empty());
    let records = loaded.pop().unwrap().records(false);
    assert!(
        matches!(&records[..], [EventPayload::Diagnostic { kind, message, .. }]
        if kind.as_str() == "agent_md_unreadable" && message.to_ascii_lowercase().contains("utf-8") && message.contains("AGENTS.md"))
    );

    fixture.engine.shutdown().await;
    fixture.config.runtime.agent_md.enabled = false;
    fixture.engine = reopen_engine(&fixture);
    let engine = &fixture.engine;
    let local = engine.create_session(selection).unwrap();
    assert!(
        engine
            .load_agent_md(local.session_id, Some("python"), None)
            .await
            .unwrap()
            .is_empty()
    );
    let loaded = engine
        .load_agent_md(local.session_id, None, Some(true))
        .await
        .unwrap();
    assert_eq!(loaded.len(), 2);
}

#[tokio::test]
async fn agent_md_checkpoint_keeps_the_same_workspace_on_read_failure_only() {
    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let session = engine.create_session(selection).unwrap().session_id;
    let path = fixture._directory.path().join("AGENTS.md");
    write_private_test_file(&path, "visible workspace rules");
    let mut current = engine.load_agent_md(session, None, None).await.unwrap();
    std::fs::write(&path, [0xff]).unwrap();
    let fallback = engine
        .checkpoint_agent_md(session, None, None, &current)
        .await
        .unwrap();
    assert_eq!(fallback[0].entries[0].content, "visible workspace rules");
    assert!(fallback[0].error.is_some());

    current[0].workspace.as_mut().unwrap().machine = "another-machine".into();
    let different = engine
        .checkpoint_agent_md(session, None, None, &current)
        .await
        .unwrap();
    assert!(different[0].entries.is_empty());
    assert!(different[0].error.is_some());

    std::fs::remove_file(path).unwrap();
    assert!(
        engine
            .checkpoint_agent_md(session, None, None, &fallback)
            .await
            .unwrap()
            .is_empty()
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn agent_document_can_opt_out_of_agent_md() {
    let (endpoint, captured) = scripted_model_server().await;
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Lean agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\nagent_md: false\npermissions: { memory: deny, cron: deny, webhook: deny, forward: deny }\n---\nLean prompt.\n",
    );
    assert!(fixture.config.runtime.agent_md.enabled);
    write_private_test_file(
        &fixture._directory.path().join("AGENTS.md"),
        "context the lean agent never sees",
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("agent-md-opt-out").unwrap(),
                selection,
                content: "run without AGENTS.md".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    let request = with_watchdog("captured fixture completion", captured)
        .await
        .unwrap();
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    assert!(!request.contains("context the lean agent never sees"));
    assert!(!request.contains("<system-reminder>"));
    assert!(
        fixture
            .engine
            .inner
            .store
            .get(session.session_id)
            .unwrap()
            .log
            .events()
            .iter()
            .all(|event| !matches!(event.payload, EventPayload::AgentMdLoaded { .. }))
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn consecutive_root_runs_keep_the_agent_md_they_started_with() {
    let (endpoint, responses, captured) = scripted_channel_server(2).await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "first agent-md run",
            scripted_text_body("first complete"),
        ))
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "second agent-md run",
            scripted_text_body("second complete"),
        ))
        .unwrap();
    let (fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    let context_path = fixture._directory.path().join("AGENTS.md");
    write_private_test_file(&context_path, "run one AGENTS.md context");
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let first = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("agent-md-first").unwrap(),
                selection: selection.clone(),
                content: "first agent-md run".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    write_private_test_file(&context_path, "run two AGENTS.md context");
    let second = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("agent-md-second").unwrap(),
                selection,
                content: "second agent-md run".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    // An edited AGENTS.md waits for the next compaction or refresh point;
    // each root run records the turn it sends (frozen context spec, 6.2).
    assert!(requests[0].contains("run one AGENTS.md context"));
    assert!(!requests[0].contains("run two AGENTS.md context"));
    assert!(requests[1].contains("run one AGENTS.md context"));
    assert!(!requests[1].contains("run two AGENTS.md context"));

    let contexts = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .into_iter()
        .filter_map(|event| {
            let EventPayload::AgentMdLoaded { entries, .. } = event.payload else {
                return None;
            };
            Some((event.run_id.unwrap(), entries[0].content.clone()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        contexts,
        vec![
            (first.run_id, "run one AGENTS.md context".into()),
            (second.run_id, "run one AGENTS.md context".into()),
        ]
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn root_run_persists_and_replays_agent_md_as_a_user_turn() {
    let (endpoint, captured) = scripted_model_server().await;
    let (mut fixture, mut selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.shutdown().await;
    fixture
        .config
        .agent_presets
        .insert("python".into(), fixture.config.agents.clone());
    fixture.engine = reopen_engine(&fixture);
    selection.preset = Some("python".into());
    let root = fixture._directory.path();
    write_private_test_file(
        &root.join(".cookie-agent/agents/AGENTS.md"),
        "overridden default context",
    );
    create_private_test_dir(&root.join(".cookie-agent/agents/python"));
    write_private_test_file(
        &root.join(".cookie-agent/agents/python/AGENTS.md"),
        "preset replay context",
    );
    write_private_test_file(&root.join("AGENTS.md"), "cwd replay context");
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("agent-md-replay").unwrap(),
                selection,
                content: "run with AGENTS.md context".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("start AGENTS.md context run");
    let request = with_watchdog("captured fixture completion", captured)
        .await
        .expect("captured AGENTS.md context request");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    let loaded = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::AgentMdLoaded { .. }))
        .expect("AGENTS.md context event");
    assert_eq!(
        loaded.origin.as_ref().map(|origin| origin.as_str()),
        Some("engine:agent-md")
    );
    let EventPayload::AgentMdLoaded { entries, .. } = &loaded.payload else {
        unreachable!()
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].source.as_str(),
        "daemon-user:agents/python/AGENTS.md"
    );
    assert_eq!(entries[0].content, "preset replay context");

    let body = request_body(&request);
    let messages = body["messages"].as_array().expect("chat messages");
    assert_eq!(messages[0]["role"], "system");
    let context = messages
        .iter()
        .find(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("<system-reminder>"))
        })
        .expect("AGENTS.md context user turn");
    let content = context["content"].as_str().unwrap();
    assert!(content.contains("# AGENTS.md"));
    assert!(content.contains("OVERRIDE any default behavior"));
    assert!(content.contains("from=\""));
    assert!(content.contains("preset replay context"));
    assert!(!content.contains("overridden default context"));
    assert!(content.contains("cwd replay context"));
    assert!(content.contains("</system-reminder>"));
    assert!(!messages[0].to_string().contains("preset replay context"));
    // The input is recorded before the run's context, so clients show it at
    // once, and the model still reads it after that context
    // (`docs/site/specs/send-feedback.md`).
    let submitted = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::UserInputSubmitted { .. }))
        .expect("the user's input");
    assert!(submitted.seq < loaded.seq);
    let position = |text: &str| {
        messages
            .iter()
            .position(|message| message["content"].to_string().contains(text))
            .expect(text)
    };
    assert!(position("preset replay context") < position("run with AGENTS.md context"));
    fixture.engine.shutdown().await;
}

/// A run writes the prompt it composes, and only then (setup spec, 5.2): a
/// session's first run writes one `system_prompt_composed`, a second run on
/// the same setup none, and a switch to an agent with another prompt one
/// more. A revert past the switch leaves the first prompt in force, and the
/// next run sends it byte for byte.
#[tokio::test]
async fn a_run_records_the_prompt_it_composes_and_a_revert_keeps_the_earlier_one() {
    let inputs = ["first run", "second run", "switched run", "after revert"];
    let (endpoint, responses, captured) = scripted_channel_server(inputs.len()).await;
    for input in inputs {
        responses
            .send(MatchedScriptedResponse::last_message_contains(
                input,
                scripted_text_body("done"),
            ))
            .expect("scripted response");
    }
    let (mut fixture, selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.shutdown().await;
    let primary = cookie_agent_protocol::AgentId::new("primary").expect("primary ID");
    let mut other = fixture.config.agents[&primary].clone();
    other.id = cookie_agent_protocol::AgentId::new("other").expect("other ID");
    other.body = "Other prompt.\n".into();
    fixture
        .config
        .agents
        .insert(other.id.clone(), other.clone());
    fixture.engine = reopen_engine(&fixture);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let mut switched = selection.clone();
    switched.agent = other.id.clone();
    let mut runs = Vec::new();
    for (input, selection) in inputs[..3].iter().zip([&selection, &selection, &switched]) {
        let started = fixture
            .engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session: session.session_id,
                    client_run_id: ClientRunId::new(input.replace(' ', "-")).unwrap(),
                    selection: selection.clone(),
                    content: (*input).into(),
                },
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("prompt record run");
        wait_for_session_not_running(&fixture.engine, session.session_id).await;
        runs.push(started.run_id);
    }
    let composed = |engine: &crate::Engine| {
        engine
            .inner
            .store
            .get(session.session_id)
            .unwrap()
            .log
            .events()
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::SystemPromptComposed { .. }))
            .map(|event| event.run_id.expect("a run's prompt"))
            .collect::<Vec<_>>()
    };
    assert_eq!(composed(&fixture.engine), [runs[0], runs[2]]);
    let (first_prompt, _) = run_prompt(&fixture.engine, session.session_id, runs[0]);
    let (switched_prompt, _) = run_prompt(&fixture.engine, session.session_id, runs[2]);
    assert!(
        switched_prompt.contains("Other prompt."),
        "{switched_prompt}"
    );
    assert_ne!(first_prompt, switched_prompt);
    assert_eq!(
        run_prompt(&fixture.engine, session.session_id, runs[1]).0,
        first_prompt
    );

    let switched_start = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .runs[&runs[2]]
        .started_seq;
    fixture
        .engine
        .revert_session(
            session.session_id,
            switched_start - 1,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            None,
        )
        .await
        .expect("revert past the switch");
    let after = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("after-revert").unwrap(),
                selection: fixture
                    .engine
                    .session_model_selection(session.session_id)
                    .expect("selection after the revert"),
                content: inputs[3].into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("run after the revert");
    wait_for_session_not_running(&fixture.engine, session.session_id).await;
    assert_eq!(composed(&fixture.engine), [runs[0]]);
    assert_eq!(
        run_prompt(&fixture.engine, session.session_id, after.run_id).0,
        first_prompt
    );
    let requests = with_watchdog("captured prompt record requests", captured)
        .await
        .expect("captured requests");
    let system = |request: &String| request_body(request)["messages"][0].clone();
    assert_eq!(system(&requests[3]), system(&requests[0]));
    assert_ne!(system(&requests[2]), system(&requests[0]));
    fixture.engine.shutdown().await;
}
