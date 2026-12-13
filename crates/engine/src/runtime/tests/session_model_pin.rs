//! A session keeps the model and the fallback chain it was frozen with when
//! the configuration's model lists change
//! (`docs/site/specs/model-fallback-lists.md` section 3.1): the change reaches
//! new sessions and explicit picks only.

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventOrigin, EventPayload, ModelSelection, RunSelection, RunStartParams,
    SessionId,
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

const A: &str = "custom.test/a-model";
const C: &str = "custom.test/c-model";
const Z: &str = "custom.test/z-model";

fn fixture() -> Fixture {
    synthetic_default_fixture_with_config(
        Some(PRIMARY),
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
    engine
        .inner
        .store
        .get(session)
        .expect("projection")
        .log
        .events()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::RunStarted {
                selection, agent, ..
            } if event.run_id == Some(started.run_id) => Some((
                selection.model.model.to_string(),
                agent
                    .selected_suffix()
                    .iter()
                    .map(|binding| binding.selection.model.to_string())
                    .collect(),
            )),
            _ => None,
        })
        .expect("run_started")
}

fn models(models: &[&str]) -> Vec<String> {
    models.iter().map(|model| (*model).to_owned()).collect()
}

#[tokio::test]
async fn sessions_keep_their_model_and_chain_when_the_default_model_changes() {
    let fixture = fixture();
    set_default_model(&fixture, A).await;
    assert_eq!(agent_chain(&fixture), models(&[A, Z]));
    let root = fixture
        .engine
        .create_session(selection(A))
        .expect("root")
        .session_id;
    let child = create_buffered_delegated_child(&fixture.engine, root);

    set_default_model(&fixture, C).await;
    assert_eq!(agent_chain(&fixture), models(&[C, Z]));

    // The first run keeps the chain the session was created with, a later
    // one the chain its last run was frozen with.
    for session in [child, root, child, root] {
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, Z])),
        );
    }

    // An explicit pick still switches the session, onto the current chain.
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

    for session in [child, root] {
        assert_eq!(
            next_run(&fixture, session).await,
            (A.to_owned(), models(&[A, Z])),
        );
    }
    fixture.engine.shutdown().await;
}
