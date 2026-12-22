//! A past run's setup is resolved from its selection against the current
//! registry, on the model it tried last, and the rules that govern a session
//! between runs are its agent's current ones
//! (`docs/site/specs/session-setup.md` sections 6.2 and 8).

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventOrigin, EventPayload, ModelSelection, PermissionAction,
    PermissionEffect, RunId, RunSelection, RunStartParams, SessionId,
};

use super::support::*;

/// `primary` runs `a-model`, then `z-model`, and may run `bash`.
const PRIMARY: &str = "---\ndescription: Primary\nmode: primary\nmodels:\n  - custom.test/a-model\n  - custom.test/z-model\npermissions:\n  bash: allow\n---\nWork.\n";

/// Runs fail at once on the unreachable endpoint, without retrying, so a run
/// falls back along its whole chain.
const NO_RETRY: &str =
    "\n[model_retry]\nstandard_retries = 0\noverload_retries = 0\nbackoff_ceiling_ms = 1\n";

const A: &str = "custom.test/a-model";
const Z: &str = "custom.test/z-model";

fn fixture() -> Fixture {
    synthetic_default_fixture_with_config(Some(PRIMARY), "http://127.0.0.1:9/v1", NO_RETRY)
        .expect("engine")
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

/// Runs `session` once and returns the run, after it ended.
async fn run_once(fixture: &Fixture, session: SessionId) -> RunId {
    static RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let id = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let engine = &fixture.engine;
    let started = start_run_when_idle(
        engine,
        RunStartParams {
            reset_fallback: false,
            session,
            client_run_id: ClientRunId::new(format!("setup-run-{id}")).expect("run ID"),
            selection: engine.session_model_selection(session).expect("selection"),
            content: "Go.".into(),
        },
        EventOrigin::new("client:setup-test").expect("origin"),
    )
    .await
    .expect("started");
    wait_for_session_not_running(engine, session).await;
    started.run_id
}

/// The model of `run`'s last attempt, by its log.
fn last_attempt(engine: &crate::Engine, session: SessionId, run: RunId) -> String {
    engine
        .inner
        .store
        .get(session)
        .expect("projection")
        .log
        .events()
        .into_iter()
        .rev()
        .filter(|event| event.run_id == Some(run))
        .find_map(|event| match event.payload {
            EventPayload::ModelAttemptStarted { resolved_model, .. } => {
                Some(resolved_model.selection.model.to_string())
            }
            _ => None,
        })
        .expect("an attempt")
}

/// Rewrites `primary` with `bash` denied, and reloads it.
async fn deny_bash(fixture: &Fixture, engine: &crate::Engine) {
    write_private_test_file(
        &fixture
            ._directory
            .path()
            .join(".cookie-agent/agents/primary.md"),
        PRIMARY.replace("bash: allow", "bash: deny"),
    );
    engine
        .reload_configuration()
        .await
        .expect("reloaded configuration");
}

fn bash_effect(engine: &crate::Engine, session: SessionId) -> PermissionEffect {
    engine
        .get_session_permissions(session)
        .expect("effective permissions")
        .permissions
        .into_iter()
        .find(|permission| permission.action == PermissionAction::BASH)
        .expect("bash permission")
        .effect
}

/// What titles, `session.compact`, and the handoff build a past run's setup
/// from: the agent's edited rules, on the model the run tried last, while
/// the engine that ran it is up and after a restart.
#[tokio::test]
async fn a_past_run_resolves_to_its_agents_current_setup_on_its_last_model() {
    let fixture = fixture();
    let session = fixture
        .engine
        .create_session(selection(A))
        .expect("session")
        .session_id;
    let run = run_once(&fixture, session).await;
    assert_eq!(last_attempt(&fixture.engine, session, run), Z);
    deny_bash(&fixture, &fixture.engine).await;

    let resolved = |engine: &crate::Engine| {
        let projection = engine.inner.store.get(session).expect("projection");
        let policy = engine
            .resolved_run_policy(&projection, run)
            .expect("resolved policy");
        let bash = policy
            .agent
            .permissions
            .iter()
            .find(|rule| rule.action == PermissionAction::BASH)
            .map(|rule| rule.effect);
        (
            policy.agent.agent.to_string(),
            policy.selected_suffix[0].selection.model.to_string(),
            bash,
            policy.internal_agents.len(),
        )
    };
    let expected = (
        "primary".to_owned(),
        Z.to_owned(),
        Some(PermissionEffect::Deny),
        3,
    );
    assert_eq!(resolved(&fixture.engine), expected);

    fixture.engine.shutdown().await;
    let reopened = reopen_engine(&fixture);
    reopened
        .reload_configuration()
        .await
        .expect("reloaded configuration");
    assert_eq!(resolved(&reopened), expected);
}

/// Between runs a session's permissions are its agent's current rules, not
/// the ones its latest run started with.
#[tokio::test]
async fn the_rules_between_runs_follow_an_edited_agent() {
    let fixture = fixture();
    let session = fixture
        .engine
        .create_session(selection(A))
        .expect("session")
        .session_id;
    run_once(&fixture, session).await;
    assert_eq!(
        bash_effect(&fixture.engine, session),
        PermissionEffect::Allow
    );

    deny_bash(&fixture, &fixture.engine).await;
    assert_eq!(
        bash_effect(&fixture.engine, session),
        PermissionEffect::Deny
    );
}

/// A run's start, last attempt, fallback and prompt in force are folded into
/// the projection's runs, so an older run's setup and prompt are read with
/// no pass over the log, before and after a restart
/// (`docs/site/specs/session-setup.md` section 6.2).
#[tokio::test]
async fn an_older_runs_setup_is_read_from_the_projection_with_no_pass() {
    crate::session::skip_reference_fold();
    let fixture = fixture();
    let session = fixture
        .engine
        .create_session(selection(A))
        .expect("session")
        .session_id;
    let older = run_once(&fixture, session).await;
    run_once(&fixture, session).await;

    let check = |engine: &crate::Engine| {
        let projection = engine.inner.store.get(session).expect("projection");
        let run = projection.runs.get(&older).expect("the older run");
        let started = projection
            .log
            .events()
            .into_iter()
            .find(|event| {
                event.run_id == Some(older)
                    && matches!(event.payload, EventPayload::RunStarted { .. })
            })
            .expect("its start")
            .seq;
        let composed = projection
            .log
            .events()
            .into_iter()
            .find(|event| {
                event.run_id == Some(older)
                    && matches!(event.payload, EventPayload::SystemPromptComposed { .. })
            })
            .expect("the prompt it composed")
            .seq;
        assert_eq!(run.started_seq, started);
        assert_eq!(
            run.last_attempt
                .as_ref()
                .map(|model| model.model.to_string()),
            Some(Z.to_owned())
        );
        assert_eq!(run.fallback_index, 1);
        assert_eq!(run.prompt_seq, Some(composed));

        projection.log.take_history_calls_for_test();
        let policy = engine
            .resolved_run_policy(&projection, older)
            .expect("resolved policy");
        assert_eq!(policy.selected_suffix[0].selection.model.to_string(), Z);
        let prompt = engine
            .run_agent_prompt(session, older)
            .expect("the prompt in force");
        assert!(prompt.contains("Work."), "{prompt}");
        // The one read is the prompt's record, by its sequence.
        let calls = projection.log.take_history_calls_for_test();
        assert!(
            calls.len() == 1 && calls[0].contains("helpers.rs"),
            "{calls:#?}"
        );
    };
    check(&fixture.engine);

    fixture.engine.shutdown().await;
    let reopened = reopen_engine(&fixture);
    reopened
        .reload_configuration()
        .await
        .expect("reloaded configuration");
    check(&reopened);
}
