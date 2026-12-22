use std::sync::Arc;

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventPayload, InternalAgentKind, ModelSelection, PermissionAction,
    PermissionEffect, PermissionRule, RunSelection, RunStartParams, SessionPermissionOverlay,
    SessionStatus, WildcardPattern,
};

use crate::{EngineError, EngineHistoryView, ToolProvider};

use super::support::*;

#[test]
fn user_internal_agent_replaces_builtin_document_and_limits() {
    let (fixture, selection) = custom_fixture_with_endpoint_primary_and_internal(
        "http://127.0.0.1:9/v1",
        "---\ndescription: Primary test agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: {}\n---\nPrimary.\n",
        Some((
            "approval.md",
            "---\ndescription: User approval\nmode: internal\nenabled: true\nmodels: [{ model: \"${parent_model}\" }]\nlimits: { timeout_ms: 1234, max_output_tokens: 345 }\npermissions: {}\n---\nUser approval prompt.\n",
        )),
        None,
        false,
    );
    let owner = frozen_root_policy(&fixture, &selection);
    let policy = fixture
        .engine
        .internal_agent_policy(
            InternalAgentKind::Approval,
            &owner,
            owner.selected_suffix.first(),
        )
        .expect("user approval policy");

    assert_eq!(
        policy.agent.document_source,
        cookie_agent_protocol::AgentDocumentSource::User
    );
    assert_eq!(policy.agent.composed_prompt, "User approval prompt.\n");
    assert_eq!(policy.limits.timeout_ms, 1234);
    assert_eq!(policy.limits.max_output_tokens, 345);
    assert!(policy.agent.permissions.is_empty());
}

#[test]
fn available_models_synthesize_default_agent_and_admit_sessions() {
    let fixture = synthetic_default_fixture(None);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestToolDefinitionProvider),
    );
    let snapshot = fixture.engine.runtime_snapshot().expect("runtime").snapshot;
    assert_eq!(snapshot.models.len(), 2);
    assert_eq!(snapshot.agents.len(), 4);
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.id.as_str() == "default")
        .expect("default agent");
    assert_eq!(agent.id.as_str(), "default");
    assert!(agent.runnable_as_root);
    assert_eq!(agent.resolved_fallback.len(), 1);
    assert_eq!(
        agent.resolved_fallback[0].model.to_string(),
        "custom.test/a-model"
    );
    assert_eq!(
        agent.resolved_fallback[0]
            .variant
            .as_ref()
            .map(|variant| variant.as_str()),
        Some("precise")
    );
    let selection = RunSelection {
        agent: agent.id.clone(),
        model: agent.resolved_fallback[0].clone(),
        preset: None,
        acp_runtime: None,
    };
    let policy = frozen_root_policy(&fixture, &selection);
    let session = fixture
        .engine
        .create_session(selection)
        .expect("synthetic-agent session");
    let frozen = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .expect("stored session")
        .creation_agent
        .clone();
    assert_eq!(
        frozen.document_source,
        cookie_agent_protocol::AgentDocumentSource::BuiltIn
    );
    assert!(frozen.delegation.is_none());
    let tool_names = fixture
        .engine
        .tool_definitions(session.session_id, &policy)
        .expect("built-in default tool definitions")
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    // `list_runtimes` and `mcp` have defaults by mode (runtimes spec 7.1),
    // and the built-in agent's own rules name no memory or cron action, so
    // its root run takes the memory default (memory spec 16.9.11) and the
    // cron default, which brings `list_agents` (cron spec 7 and 8.1).
    assert_eq!(
        tool_names,
        [
            "asset_delete",
            "asset_list",
            "asset_read",
            "asset_write",
            "attach_machine",
            "bash",
            "cron_create",
            "cron_delete",
            "cron_list",
            "cron_run",
            "cron_update",
            "detach_machine",
            "edit",
            "fixture_mcp",
            "forward_create",
            "forward_delete",
            "forward_list",
            "list_agents",
            "list_runtimes",
            "memory_delete",
            "memory_edit",
            "memory_read",
            "memory_search",
            "memory_write",
            "read",
            "share_link",
            "webhook_create",
            "webhook_delete",
            "webhook_list",
            "webhook_update",
            "write",
        ]
    );
    assert!(frozen.permissions.iter().any(|rule| {
        rule.action == PermissionAction::READ
            && rule.resource.as_str() == "store-v3.json"
            && rule.effect == cookie_agent_protocol::PermissionEffect::Deny
    }));
    assert!(frozen.permissions.iter().any(|rule| {
        rule.action == PermissionAction::WRITE
            && rule.resource.as_str() == "*"
            && rule.effect == cookie_agent_protocol::PermissionEffect::Ask
    }));
    for (action, resource, expected) in [
        (
            PermissionAction::READ,
            ".env",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "nested/.env.local",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            ".env.example",
            cookie_agent_protocol::PermissionEffect::Allow,
        ),
        (
            PermissionAction::READ,
            "nested/.env.example",
            cookie_agent_protocol::PermissionEffect::Allow,
        ),
        (
            PermissionAction::READ,
            "store-v3.json",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "nested/store-v3.json",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "id_ed25519",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            ".netrc",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "application_default_credentials.json",
            cookie_agent_protocol::PermissionEffect::Deny,
        ),
        (
            PermissionAction::READ,
            "src/lib.rs",
            cookie_agent_protocol::PermissionEffect::Allow,
        ),
        (
            PermissionAction::WRITE,
            "src/lib.rs",
            cookie_agent_protocol::PermissionEffect::Ask,
        ),
        (
            PermissionAction::BASH,
            "cargo test",
            cookie_agent_protocol::PermissionEffect::Ask,
        ),
        (
            PermissionAction::SUBAGENT,
            "worker",
            cookie_agent_protocol::PermissionEffect::Ask,
        ),
    ] {
        assert_eq!(
            crate::permissions::effective_permission(
                &frozen,
                &action,
                resource,
                Some(fixture.engine.inner.runtimes.local_workspace_root()),
            )
            .0,
            expected,
            "{action:?} {resource}"
        );
    }
}

#[test]
fn tool_definitions_enforce_sparse_permissions_and_delegate_structure() {
    let sparse_agent = "---\ndescription: Sparse tool test agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/a-model\", variant: null }]\npermissions:\n  read: allow\n  write: deny\n  bash: deny\n---\nTest sparse tool visibility.\n";
    let mut fixture = synthetic_default_fixture(Some(sparse_agent));
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestToolDefinitionProvider),
    );
    let snapshot = fixture.engine.runtime_snapshot().expect("runtime").snapshot;
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.id.as_str() == "primary")
        .expect("sparse primary agent");
    let selection = RunSelection {
        agent: agent.id.clone(),
        model: agent.resolved_fallback[0].clone(),
        preset: None,
        acp_runtime: None,
    };
    let mut policy = frozen_root_policy(&fixture, &selection);
    let session = fixture
        .engine
        .create_session(selection)
        .expect("sparse-agent session");

    let definitions = fixture
        .engine
        .tool_definitions(session.session_id, &policy)
        .expect("structurally gated sparse tool definitions");
    assert_eq!(
        definitions
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        // A primary agent that names no MCP, `list_runtimes`, memory, cron,
        // or attach rule gets them by default in a root run.
        [
            "asset_delete",
            "asset_list",
            "asset_read",
            "asset_write",
            "attach_machine",
            "cron_create",
            "cron_delete",
            "cron_list",
            "cron_run",
            "cron_update",
            "detach_machine",
            "fixture_mcp",
            "forward_create",
            "forward_delete",
            "forward_list",
            "list_agents",
            "list_runtimes",
            "memory_delete",
            "memory_edit",
            "memory_read",
            "memory_search",
            "memory_write",
            "read",
            "share_link",
            "webhook_create",
            "webhook_delete",
            "webhook_list",
            "webhook_update",
        ]
    );
    assert!(
        !serde_json::to_string(&definitions)
            .expect("serialize provider tool definitions")
            .contains("result_truncation")
    );

    let worker = "---\ndescription: Worker tool target\nmode: subagent\nenabled: true\nmodels: []\npermissions: {}\n---\nTest worker.\n";
    fixture = synthetic_default_fixture(Some(worker));
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestToolDefinitionProvider),
    );
    let snapshot = fixture.engine.runtime_snapshot().expect("runtime").snapshot;
    let default = snapshot
        .agents
        .iter()
        .find(|agent| agent.id.as_str() == "default")
        .expect("built-in default agent");
    let selection = RunSelection {
        agent: default.id.clone(),
        model: default.resolved_fallback[0].clone(),
        preset: None,
        acp_runtime: None,
    };
    policy = frozen_root_policy(&fixture, &selection);
    // The default document has delegate permission but no named target; supply
    // valid frozen target metadata to exercise the structural gate's open path.
    policy.agent.delegation = Some(cookie_agent_protocol::FrozenDelegationPolicy {
        targets: vec![AgentId::new("primary").expect("worker agent ID")],
        effective_depth_ceiling: 3,
    });
    let session = fixture
        .engine
        .create_session(selection)
        .expect("default-agent session");
    assert_eq!(
        fixture
            .engine
            .tool_definitions(session.session_id, &policy)
            .expect("delegate-enabled default tool definitions")
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>(),
        [
            "asset_delete",
            "asset_list",
            "asset_read",
            "asset_write",
            "attach_machine",
            "bash",
            "cron_create",
            "cron_delete",
            "cron_list",
            "cron_run",
            "cron_update",
            "delegate",
            "detach_machine",
            "edit",
            "fixture_mcp",
            "forward_create",
            "forward_delete",
            "forward_list",
            "list_agents",
            "list_runtimes",
            "memory_delete",
            "memory_edit",
            "memory_read",
            "memory_search",
            "memory_write",
            "read",
            "share_link",
            "webhook_create",
            "webhook_delete",
            "webhook_list",
            "webhook_update",
            "write",
        ]
    );
}

#[tokio::test]
async fn published_tool_order_is_stable_across_registration_and_overlay_order() {
    async fn definitions(reversed: bool) -> Vec<oven_sdk::ToolDefinition> {
        let agent = "---\ndescription: Tool ordering agent\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/a-model\", variant: null }]\npermissions: {}\n---\nTest stable tool ordering.\n";
        let fixture = synthetic_default_fixture(Some(agent));
        let providers: Vec<Arc<dyn ToolProvider>> = if reversed {
            vec![
                Arc::new(OrderedToolDefinitionProvider {
                    id: "test.ordered_definition.middle",
                    tools: vec![("middle", "bash")],
                }),
                Arc::new(OrderedToolDefinitionProvider {
                    id: "test.ordered_definition.edges",
                    tools: vec![("zeta", "read"), ("alpha", "write")],
                }),
            ]
        } else {
            vec![
                Arc::new(OrderedToolDefinitionProvider {
                    id: "test.ordered_definition.edges",
                    tools: vec![("alpha", "write"), ("zeta", "read")],
                }),
                Arc::new(OrderedToolDefinitionProvider {
                    id: "test.ordered_definition.middle",
                    tools: vec![("middle", "bash")],
                }),
            ]
        };
        for provider in providers {
            fixture
                .engine
                .register_tool_provider(crate::ToolLayer::Local, provider);
        }
        let snapshot = fixture.engine.runtime_snapshot().unwrap().snapshot;
        let selected = snapshot
            .agents
            .iter()
            .find(|agent| agent.id.as_str() == "primary")
            .unwrap();
        let selection = RunSelection {
            agent: selected.id.clone(),
            model: selected.resolved_fallback[0].clone(),
            preset: None,
            acp_runtime: None,
        };
        let policy = frozen_root_policy(&fixture, &selection);
        let session = fixture.engine.create_session(selection).unwrap();
        let mut rules = vec![
            PermissionRule {
                runtime: None,
                action: PermissionAction::READ,
                resource: WildcardPattern::new("*").unwrap(),
                effect: PermissionEffect::Allow,
            },
            PermissionRule {
                runtime: None,
                action: PermissionAction::WRITE,
                resource: WildcardPattern::new("*").unwrap(),
                effect: PermissionEffect::Allow,
            },
            PermissionRule {
                runtime: None,
                action: PermissionAction::BASH,
                resource: WildcardPattern::new("*").unwrap(),
                effect: PermissionEffect::Allow,
            },
        ];
        if reversed {
            rules.reverse();
        }
        fixture
            .engine
            .append(
                session.session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::SessionPermissionOverlaySet {
                    overlay: SessionPermissionOverlay {
                        rules,
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap();
        fixture
            .engine
            .tool_definitions(session.session_id, &policy)
            .unwrap()
    }

    let forward = definitions(false).await;
    let reversed = definitions(true).await;
    assert_eq!(
        forward
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        [
            "alpha",
            "asset_delete",
            "asset_list",
            "asset_read",
            "asset_write",
            "attach_machine",
            "cron_create",
            "cron_delete",
            "cron_list",
            "cron_run",
            "cron_update",
            "detach_machine",
            "forward_create",
            "forward_delete",
            "forward_list",
            "list_agents",
            "list_runtimes",
            "memory_delete",
            "memory_edit",
            "memory_read",
            "memory_search",
            "memory_write",
            "middle",
            "share_link",
            "webhook_create",
            "webhook_delete",
            "webhook_list",
            "webhook_update",
            "zeta",
        ]
    );
    assert_eq!(
        serde_json::to_value(forward).unwrap(),
        serde_json::to_value(reversed).unwrap()
    );
}

#[test]
fn runtime_snapshot_model_descriptor_preserves_compiled_variant_order() {
    let fixture = synthetic_default_fixture(None);
    let snapshot = fixture.engine.runtime_snapshot().expect("runtime").snapshot;
    let descriptor = snapshot
        .models
        .iter()
        .find(|model| model.key.to_string() == "custom.test/a-model")
        .expect("runtime model descriptor");
    let runtime = fixture.manager.current();
    let compiled = runtime
        .models()
        .get(&descriptor.key)
        .expect("compiled runtime model");

    assert_eq!(descriptor.variant_order, compiled.model.variant_order);
}

#[test]
fn synthetic_default_replaces_no_authored_agent_and_unknown_models_are_diagnostic() {
    let fixture = synthetic_default_fixture(Some(
        "---\ndescription: Unknown primary\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/missing\", variant: base }]\npermissions: {}\n---\nUnknown prompt.\n",
    ));
    let error = fixture
        .engine
        .create_session(RunSelection {
            agent: AgentId::new("primary").expect("primary agent ID"),
            model: ModelSelection {
                model: "custom.test/missing".parse().expect("unknown model"),
                variant: None,
            },
            preset: None,
            acp_runtime: None,
        })
        .expect_err("unknown model should reject explicit session selection");
    assert!(matches!(error, EngineError::UnknownAgentModel { .. }));
    drop(fixture);

    let (runnable, _) = custom_fixture();
    let snapshot = runnable
        .engine
        .runtime_snapshot()
        .expect("runtime")
        .snapshot;
    assert!(
        snapshot
            .agents
            .iter()
            .any(|agent| agent.id.as_str() == "primary")
    );
    assert!(
        !snapshot
            .agents
            .iter()
            .any(|agent| agent.id.as_str() == "default")
    );
}

#[tokio::test]
async fn agent_presets_materialize_effective_registries_and_persist_selection() {
    let (mut fixture, shared_selection) = custom_fixture();
    fixture.engine.shutdown().await;

    let primary_id = AgentId::new("primary").expect("primary agent ID");
    let mut python_agents = fixture.config.agents.clone();
    let mut python_primary = python_agents[&primary_id].clone();
    python_primary.frontmatter.description = "Python preset primary".into();
    python_primary.body = "Use Python for this task.\n".into();
    python_agents.insert(primary_id.clone(), python_primary);
    let reviewer_id = AgentId::new("reviewer").expect("reviewer agent ID");
    let mut reviewer = fixture.config.agents[&primary_id].clone();
    reviewer.id = reviewer_id.clone();
    reviewer.frontmatter.description = "Python-only reviewer".into();
    reviewer.body = "Review Python code.\n".into();
    python_agents.insert(reviewer_id.clone(), reviewer);
    fixture
        .config
        .agent_presets
        .insert("python".into(), python_agents);

    let mut no_root_agents = fixture.config.agents.clone();
    no_root_agents
        .get_mut(&primary_id)
        .expect("primary agent")
        .frontmatter
        .enabled = false;
    fixture
        .config
        .agent_presets
        .insert("no-root".into(), no_root_agents);
    fixture.engine = reopen_engine(&fixture);

    let snapshot = &fixture.engine.current_runtime().result.snapshot;
    let shared_primary = snapshot
        .agents
        .iter()
        .find(|agent| agent.preset.is_none() && agent.id == primary_id)
        .expect("shared primary descriptor");
    assert_eq!(shared_primary.description, "Primary test agent");
    let python_primary = snapshot
        .agents
        .iter()
        .find(|agent| agent.preset.as_deref() == Some("python") && agent.id == primary_id)
        .expect("Python primary descriptor");
    assert_eq!(python_primary.description, "Python preset primary");
    assert!(
        snapshot
            .agents
            .iter()
            .any(|agent| { agent.preset.as_deref() == Some("python") && agent.id == reviewer_id })
    );
    assert!(snapshot.agents.iter().any(|agent| {
        agent.preset.as_deref() == Some("no-root") && agent.id.as_str() == "default"
    }));
    assert!(snapshot.agents.iter().any(|agent| {
        agent.preset.as_deref() == Some("python") && agent.id.as_str() == "approval"
    }));

    let preset_selection = RunSelection {
        agent: reviewer_id,
        model: shared_selection.model.clone(),
        preset: Some("python".into()),
        acp_runtime: None,
    };
    let created = fixture
        .engine
        .create_session(preset_selection.clone())
        .expect("preset session");
    assert_eq!(created.creation_selection, preset_selection);
    assert_eq!(
        fixture
            .engine
            .inner
            .store
            .get(created.session_id)
            .expect("preset projection")
            .creation_agent
            .description,
        "Python-only reviewer"
    );
    let unavailable = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: created.session_id,
                client_run_id: ClientRunId::new("unavailable-preset-agent").expect("run ID"),
                selection: RunSelection {
                    preset: Some("no-root".into()),
                    ..preset_selection.clone()
                },
                content: "agent is absent in this preset".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect_err("missing preset agent is rejected");
    assert!(matches!(unavailable, EngineError::InvalidRuntimeAgent(_)));
    assert!(matches!(
        fixture.engine.create_session(RunSelection {
            preset: Some("missing".into()),
            ..shared_selection
        }),
        Err(EngineError::UnknownAgentPreset(name)) if name == "missing"
    ));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn root_run_preset_switch_freezes_replay_and_delegation_inheritance() {
    let (endpoint, server) = scripted_preset_switch_delegation_server().await;
    let (mut fixture, shared_selection) = custom_fixture_with_endpoint(&endpoint);
    fixture.engine.shutdown().await;
    // Memory, cron, assets, webhooks, and forwards stay off: their prompt section and
    // tools do not fit the small context the historical compaction below
    // works in.
    for agent in fixture.config.agents.values_mut() {
        for key in ["memory", "cron", "asset", "webhook", "forward"] {
            agent.frontmatter.permissions.insert(
                key.parse().expect("permission key"),
                cookie_agent_config::PermissionValue::Effect(PermissionEffect::Deny),
            );
        }
    }
    let primary_id = AgentId::new("primary").expect("primary ID");
    let worker_id = AgentId::new("worker").expect("worker ID");
    let mut python_agents = fixture.config.agents.clone();
    python_agents
        .get_mut(&primary_id)
        .expect("preset primary")
        .frontmatter
        .description = "Python preset primary".into();
    python_agents
        .get_mut(&worker_id)
        .expect("preset worker")
        .frontmatter
        .description = "Python preset worker".into();
    let mut compaction = fixture.config.agents[&primary_id].clone();
    compaction.id = AgentId::new("compaction").expect("compaction ID");
    compaction.frontmatter.description = "Python preset compaction".into();
    compaction.frontmatter.mode = cookie_agent_config::AgentMode::Internal;
    compaction.frontmatter.models = vec![cookie_agent_config::AgentModelFallback {
        model: cookie_agent_config::AgentModelRef::ParentModel,
        variant: None,
        cache: None,
    }];
    compaction.frontmatter.limits = cookie_agent_config::AgentLimits {
        timeout_ms: 30_000,
        max_output_tokens: 2_048,
    };
    compaction.body = "Python preset compaction prompt.\n".into();
    python_agents.insert(compaction.id.clone(), compaction);
    fixture
        .config
        .agent_presets
        .insert("python".into(), python_agents);
    fixture.engine = reopen_engine(&fixture);
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );

    let parent = fixture
        .engine
        .create_session(shared_selection.clone())
        .expect("shared parent");
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("shared-before-preset").expect("run ID"),
                selection: shared_selection.clone(),
                content: "complete the shared run".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("shared run");
    wait_for_session_not_running(&fixture.engine, parent.session_id).await;

    let preset_selection = RunSelection {
        preset: Some("python".into()),
        ..shared_selection
    };
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent.session_id,
                client_run_id: ClientRunId::new("preset-delegation-run").expect("run ID"),
                selection: preset_selection,
                content: "delegate after switching presets".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("preset run");
    let child = await_child(
        &fixture.engine,
        parent.session_id,
        "preset child completion",
        |child| child.status == SessionStatus::Completed,
    )
    .await;
    wait_for_session_not_running(&fixture.engine, parent.session_id).await;

    let parent_projection = fixture
        .engine
        .inner
        .store
        .get(parent.session_id)
        .expect("parent projection");
    let shared_run = parent_projection
        .runs
        .values()
        .find(|run| run.client_run_id.as_str() == "shared-before-preset")
        .expect("shared run projection");
    let preset_run = parent_projection
        .runs
        .values()
        .find(|run| run.client_run_id.as_str() == "preset-delegation-run")
        .expect("preset run projection");
    assert_eq!(shared_run.selection.preset, None);
    assert_eq!(shared_run.agent.description, "Primary test agent");
    assert_eq!(preset_run.selection.preset.as_deref(), Some("python"));
    assert_eq!(preset_run.agent.description, "Python preset primary");
    let child_projection = fixture
        .engine
        .inner
        .store
        .get(child.session_id)
        .expect("preset child projection");
    assert_eq!(
        child_projection.meta.creation_selection.preset.as_deref(),
        Some("python")
    );
    assert_eq!(
        child_projection.creation_agent.description,
        "Python preset worker"
    );
    // A later run of the delegated child stays on its creation preset, whatever
    // preset the request names, and re-resolves its agent there by ID.
    let mut switched_child = child_projection.meta.creation_selection.clone();
    switched_child.preset = None;
    let (child_policy, child_selection) = fixture
        .engine
        .freeze_delegated_selection(
            &child_projection.creation_agent,
            child_projection.meta.creation_selection.preset.as_deref(),
            &switched_child,
            None,
            crate::policy::ResultLimits {
                tool_output: crate::preview::PreviewLimits::halves(100, 10_000),
            },
            &crate::permissions::MemoryVariables::default(),
        )
        .expect("delegated child stays pinned to its preset");
    assert_eq!(child_selection.preset.as_deref(), Some("python"));
    assert_eq!(child_policy.agent.description, "Python preset worker");

    fixture.engine.shutdown().await;
    fixture.config.agent_presets.clear();
    drop(fixture.engine);
    let reopened = reopen_engine_parts(&fixture._directory, &fixture.config, &fixture.manager);
    let replayed = reopened
        .inner
        .store
        .get(parent.session_id)
        .expect("replayed parent");
    let replayed_run = replayed
        .runs
        .values()
        .find(|run| run.client_run_id.as_str() == "preset-delegation-run")
        .expect("replayed preset run");
    assert_eq!(replayed_run.selection.preset.as_deref(), Some("python"));
    assert_eq!(replayed_run.agent.description, "Python preset primary");
    let replayed_events = replayed.log.events();
    let frozen_run_started = replayed_events
        .iter()
        .find(|event| {
            event.run_id == Some(replayed_run.id)
                && matches!(event.payload, EventPayload::RunStarted { .. })
        })
        .expect("frozen preset run start");
    let EventPayload::RunStarted {
        internal_agents, ..
    } = &frozen_run_started.payload
    else {
        unreachable!("matched run start")
    };
    let frozen_compaction = internal_agents
        .iter()
        .find(|definition| definition.kind == InternalAgentKind::ContextCompaction)
        .expect("frozen preset compaction definition");
    assert_eq!(
        frozen_compaction.composed_prompt,
        "Python preset compaction prompt.\n"
    );
    for partial_len in [1, 2] {
        let mut partial = frozen_run_started.clone();
        let EventPayload::RunStarted {
            internal_agents, ..
        } = &mut partial.payload
        else {
            unreachable!("cloned run start")
        };
        internal_agents.truncate(partial_len);
        assert!(partial.validate().is_err());
        let encoded = serde_json::to_value(partial).expect("serialize partial run start");
        assert!(serde_json::from_value::<cookie_agent_protocol::StoredEvent>(encoded).is_err());
    }
    assert!(
        !reopened
            .get_history(parent.session_id, EngineHistoryView::Assembled)
            .await
            .expect("historical assembled history")
            .is_empty()
    );
    assert!(
        reopened
            .compact_session(
                parent.session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap()
            )
            .await
            .expect("historical manual compaction")
    );
    let requests = with_watchdog("server fixture completion", server)
        .await
        .expect("preset switch server");
    assert_eq!(requests.len(), 5);
    // A past run's setup is resolved now (`docs/site/specs/session-setup.md`
    // section 6.2): with its preset gone, the shared compaction agent
    // summarizes.
    assert!(
        !requests[4].contains("Python preset compaction prompt"),
        "{}",
        requests[4]
    );
    assert!(
        requests[4].contains(crate::runtime::compaction::COMPACTION_PROMPT_INTRO),
        "{}",
        requests[4]
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn history_selections_fall_back_best_effort_and_explicit_ones_stay_strict() {
    let (fixture, selection) = custom_fixture_with_endpoint("http://127.0.0.1:9/v1");
    let runtime = fixture.engine.current_runtime();
    let repair = |selection: &RunSelection| {
        crate::policy::best_effort_root_selection(&runtime, selection).expect("repaired")
    };
    // A selection that still matches the live runtime is left alone.
    assert_eq!(repair(&selection), selection);

    let missing_model = ModelSelection {
        model: "custom.test/group/retired".parse().expect("model key"),
        variant: None,
    };
    // A model that is gone falls back to the agent's default model.
    let mut gone_model = selection.clone();
    gone_model.model = missing_model.clone();
    assert_eq!(repair(&gone_model), selection);
    // A variant the model no longer offers falls back to its default.
    let mut gone_variant = selection.clone();
    gone_variant.model.variant = Some("retired".parse().expect("variant"));
    assert_eq!(repair(&gone_variant), selection);
    // A preset that is gone falls back to the shared agents.
    let mut gone_preset = selection.clone();
    gone_preset.preset = Some("retired".into());
    assert_eq!(repair(&gone_preset), selection);
    // An agent that is gone falls back to the default agent and its model.
    let gone_agent = RunSelection {
        agent: AgentId::new("retired").expect("agent"),
        model: missing_model,
        preset: None,
        acp_runtime: None,
    };
    let repaired = repair(&gone_agent);
    assert_eq!(repaired.agent.as_str(), "primary");
    assert_eq!(repaired.model, selection.model);

    // An explicit request that differs from the session's history is not
    // repaired: naming a missing agent still fails.
    let session = fixture
        .engine
        .create_session(selection.clone())
        .expect("session");
    let explicit = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("explicit-missing-agent").expect("run ID"),
                selection: gone_agent,
                content: "explicit".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await;
    assert!(explicit.is_err());
    fixture.engine.shutdown().await;
}
