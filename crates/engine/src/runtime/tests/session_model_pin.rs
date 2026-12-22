//! A session keeps its model when the configuration's model lists change,
//! and its next run falls back along its agent's current list
//! (`docs/site/specs/session-setup.md` sections 2 and 6.1).

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventOrigin, EventPayload, ModelSelection, RunId, RunSelection,
    RunStartParams, SessionId, SessionOrigin,
};

use super::support::*;

/// `primary` runs `${default_model}`, then `z-model`.
const PRIMARY: &str = "---\ndescription: Primary\nmode: primary\nmodels:\n  - ${default_model}\n  - custom.test/z-model\npermissions: {}\n---\nWork.\n";

/// A third model of `custom.test`, beside the fixture's `a-model` and
/// `z-model`.
const C_MODEL: &str = "\n[providers.\"custom.test\".models.\"c-model\"]\ndisplay_name = \"C Model\"\ncapabilities = { input = [\"text\"], output = [\"text\"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = true, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = true, native_replay = \"unsupported\", media = {} }\n";

/// Runs fail at once on the unreachable endpoint, without retrying, so a
/// test reads the model and chain each run started with.
const NO_RETRY: &str =
    "\n[model_retry]\nstandard_retries = 0\noverload_retries = 0\nbackoff_ceiling_ms = 1\n";

/// `primary` with three models of its own, in the order a, c, z.
const THREE: &str = "---\ndescription: Primary\nmode: primary\nmodels:\n  - custom.test/a-model\n  - custom.test/c-model\n  - custom.test/z-model\npermissions: {}\n---\nWork.\n";

const A: &str = "custom.test/a-model";
const C: &str = "custom.test/c-model";
const Z: &str = "custom.test/z-model";

fn fixture() -> Fixture {
    fixture_with(PRIMARY)
}

fn fixture_with(agent: &str) -> Fixture {
    synthetic_default_fixture_with_config(
        Some(agent),
        "http://127.0.0.1:9/v1",
        &format!("{C_MODEL}{NO_RETRY}"),
    )
    .expect("engine")
}

fn config_path(fixture: &Fixture) -> std::path::PathBuf {
    fixture._directory.path().join(".cookie-agent/config.toml")
}

async fn set_default_model(fixture: &Fixture, model: &str) {
    let revision = fixture
        .engine
        .configuration_documents()
        .await
        .expect("documents")
        .revision;
    fixture
        .engine
        .apply_config_changes(
            revision,
            vec![crate::ConfigChange::Set {
                key: vec!["default_model".to_owned()],
                value: serde_json::json!(model),
            }],
        )
        .await
        .expect("applied change");
}

/// The models of `primary`'s chain in the live registry.
fn agent_chain(fixture: &Fixture) -> Vec<String> {
    fixture
        .engine
        .runtime_snapshot()
        .expect("runtime")
        .snapshot
        .agents
        .into_iter()
        .find(|agent| agent.id.as_str() == "primary" && agent.preset.is_none())
        .expect("primary")
        .resolved_fallback
        .iter()
        .map(|selection| selection.model.to_string())
        .collect()
}

fn selection(model: &str) -> RunSelection {
    RunSelection {
        agent: AgentId::new("primary").expect("agent"),
        model: ModelSelection {
            model: model.parse().expect("model"),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    }
}

/// Starts a run of `session` with the selection it remembers, as a message
/// or a wake does, and returns the model it started on and the models of its
/// chain from there.
async fn next_run(fixture: &Fixture, session: SessionId) -> (String, Vec<String>) {
    let engine = &fixture.engine;
    let selection = engine.session_model_selection(session).expect("selection");
    let started = start_run_when_idle(
        engine,
        RunStartParams {
            reset_fallback: false,
            session,
            client_run_id: ClientRunId::new(format!("pin-{}", SessionId::new_v7()))
                .expect("run ID"),
            selection,
            content: "Go.".into(),
        },
        EventOrigin::new("client:pin-test").expect("origin"),
    )
    .await
    .expect("started");
    wait_for_session_not_running(engine, session).await;
    let projection = engine.inner.store.get(session).expect("projection");
    (
        projection.runs[&started.run_id]
            .selection
            .model
            .model
            .to_string(),
        admitted_chain(engine, session, started.run_id),
    )
}

/// The chain admission resolves for `run`'s selection: what a run of history
/// format 9 starts with, as it records no chain (setup spec, 5.1).
fn admitted_chain(engine: &crate::Engine, session: SessionId, run: RunId) -> Vec<String> {
    let projection = engine.inner.store.get(session).expect("projection");
    let selection = &projection.runs[&run].selection;
    let memory = engine.memory_variables(session);
    let (policy, _) = match &projection.meta.origin {
        SessionOrigin::Root => engine.freeze_root_selection(selection, true, None, &memory),
        SessionOrigin::Delegated { .. } => engine.freeze_delegated_selection(
            &projection.creation_agent,
            projection.meta.creation_selection.preset.as_deref(),
            selection,
            None,
            crate::policy::ResultLimits::from_config(&engine.inner.config.load().runtime),
            &memory,
        ),
    }
    .expect("admitted policy");
    policy
        .selected_suffix
        .iter()
        .map(|binding| binding.selection.model.to_string())
        .collect()
}

fn models(models: &[&str]) -> Vec<String> {
    models.iter().map(|model| (*model).to_owned()).collect()
}

/// An edited list reaches the next run of an existing session: its model
/// runs first, ahead of the list when the list no longer names it.
#[tokio::test]
async fn an_edited_list_reaches_the_next_run_with_the_sessions_model_in_front() {
    let fixture = fixture();
    set_default_model(&fixture, A).await;
    assert_eq!(agent_chain(&fixture), models(&[A, Z]));
    let root = fixture
        .engine
        .create_session(selection(A))
        .expect("root")
        .session_id;
    let child = create_buffered_delegated_child(&fixture.engine, root);
    for session in [child, root] {
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, Z])),
        );
    }

    set_default_model(&fixture, C).await;
    assert_eq!(agent_chain(&fixture), models(&[C, Z]));
    for session in [child, root] {
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, C, Z])),
        );
    }

    // An explicit pick switches the session onto the current list.
    assert!(
        fixture
            .engine
            .select_model(
                child,
                selection(C),
                EventOrigin::new("client:pin-test").expect("origin"),
            )
            .await
            .expect("explicit pick")
    );
    assert_eq!(
        next_run(&fixture, child).await,
        (C.to_owned(), models(&[C, Z]))
    );
    fixture.engine.shutdown().await;
}

/// The notices of `session`'s run `run` that its model was not available.
fn model_notices(
    fixture: &Fixture,
    session: SessionId,
    run: cookie_agent_protocol::RunId,
) -> usize {
    fixture
        .engine
        .inner
        .store
        .get(session)
        .expect("projection")
        .log
        .events()
        .into_iter()
        .filter(|event| {
            event.run_id == Some(run)
                && matches!(&event.payload, EventPayload::Diagnostic { kind, .. } if kind.as_str() == "model_unavailable")
        })
        .count()
}

#[tokio::test]
async fn a_session_whose_model_is_removed_falls_back_to_its_agents_current_default() {
    let fixture = fixture();
    set_default_model(&fixture, C).await;
    let root = fixture
        .engine
        .create_session(selection(C))
        .expect("root")
        .session_id;
    let child = create_buffered_delegated_child(&fixture.engine, root);

    set_default_model(&fixture, A).await;
    let path = config_path(&fixture);
    let text = std::fs::read_to_string(&path).expect("config");
    assert!(text.contains(C_MODEL.trim()));
    write_private_test_file(&path, text.replace(C_MODEL.trim(), ""));
    fixture
        .engine
        .reload_configuration()
        .await
        .expect("reloaded configuration");
    assert_eq!(agent_chain(&fixture), models(&[A, Z]));

    // The root first: the child's failed run wakes it with its report.
    for session in [root, child] {
        let params = RunStartParams {
            reset_fallback: false,
            session,
            client_run_id: ClientRunId::new(format!("gone-{session}")).expect("run ID"),
            selection: fixture
                .engine
                .session_model_selection(session)
                .expect("selection"),
            content: "Go.".into(),
        };
        let origin = EventOrigin::new("client:pin-test").expect("origin");
        let started = start_run_when_idle(&fixture.engine, params.clone(), origin.clone())
            .await
            .expect("started");
        wait_for_session_not_running(&fixture.engine, session).await;
        let projection = fixture.engine.inner.store.get(session).expect("projection");
        let run = &projection.runs[&started.run_id];
        // The list as it is, from its head, said once.
        assert_eq!(run.selection.model.model.to_string(), A);
        assert_eq!(
            admitted_chain(&fixture.engine, session, started.run_id),
            models(&[A, Z])
        );
        assert_eq!(model_notices(&fixture, session, started.run_id), 1);
        // A retry answers with the run its first try started, although that
        // run started on another model than the retry names.
        assert_eq!(params.selection.model.model.to_string(), C);
        let retried = fixture
            .engine
            .start_run(params, origin)
            .await
            .expect("retry");
        assert_eq!(retried.run_id, started.run_id);
        // The next run is on the model the session moved to, without a notice.
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, Z])),
        );
    }
    fixture.engine.shutdown().await;
}

async fn pick(fixture: &Fixture, session: SessionId, model: &str) {
    fixture
        .engine
        .select_model(
            session,
            selection(model),
            EventOrigin::new("client:pin-test").expect("origin"),
        )
        .await
        .expect("explicit pick");
}

/// A pick moves to the front of its agent's chain and the others follow in
/// order (`docs/site/specs/delegate-model-effort.md` section 4.4), for a
/// root and a delegated session alike.
#[tokio::test]
async fn a_pick_runs_first_and_the_chains_other_models_follow() {
    let fixture = fixture_with(THREE);
    assert_eq!(agent_chain(&fixture), models(&[A, C, Z]));
    let root = fixture
        .engine
        .create_session(selection(A))
        .expect("root")
        .session_id;
    let child = create_buffered_delegated_child(&fixture.engine, root);
    for session in [root, child] {
        for (picked, expected) in [
            (C, models(&[C, A, Z])),
            (Z, models(&[Z, A, C])),
            (A, models(&[A, C, Z])),
        ] {
            pick(&fixture, session, picked).await;
            assert_eq!(
                next_run(&fixture, session).await,
                (picked.to_owned(), expected),
                "{picked}"
            );
        }
    }
    fixture.engine.shutdown().await;
}

/// A pick goes to the front of its agent's current list and the list's other
/// live models follow, whether or not they came before it.
#[tokio::test]
async fn a_pick_moves_to_the_front_of_its_agents_current_list() {
    let fixture = fixture_with(THREE);
    let root = fixture
        .engine
        .create_session(selection(A))
        .expect("root")
        .session_id;
    let child = create_buffered_delegated_child(&fixture.engine, root);
    for session in [root, child] {
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, C, Z]))
        );
    }

    // Without the middle model, the first and last of the kept chain
    // remain live.
    let path = config_path(&fixture);
    let text = std::fs::read_to_string(&path).expect("config");
    write_private_test_file(&path, text.replace(C_MODEL.trim(), ""));
    fixture
        .engine
        .reload_configuration()
        .await
        .expect("reloaded configuration");

    for session in [root, child] {
        pick(&fixture, session, Z).await;
        assert_eq!(
            next_run(&fixture, session).await,
            (Z.to_owned(), models(&[Z, A])),
            "a model before the pick that is no longer live drops out",
        );
        pick(&fixture, session, A).await;
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, Z])),
        );
    }
    fixture.engine.shutdown().await;
}

/// `primary` with two models of its own, a then c.
const TWO: &str = "---\ndescription: Primary\nmode: primary\nmodels:\n  - custom.test/a-model\n  - custom.test/c-model\npermissions: {}\n---\nWork.\n";

/// A delegated session can be picked onto any live model, not only its
/// agent's (`docs/site/specs/delegate-model-effort.md` section 4.1): the
/// model runs first and the agent's chain follows.
#[tokio::test]
async fn a_delegated_session_is_picked_onto_a_model_outside_its_agents_chain() {
    let fixture = fixture_with(TWO);
    assert_eq!(agent_chain(&fixture), models(&[A, C]));
    let root = fixture
        .engine
        .create_session(selection(A))
        .expect("root")
        .session_id;
    let child = create_buffered_delegated_child(&fixture.engine, root);
    pick(&fixture, child, Z).await;
    assert_eq!(
        next_run(&fixture, child).await,
        (Z.to_owned(), models(&[Z, A, C]))
    );
    fixture.engine.shutdown().await;
}
