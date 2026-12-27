//! ACP agents (`docs/site/specs/acp-agents.md`): runtime-hosted agents
//! registered as `<runtime>-<agent>`, whose runs the ACP runner takes,
//! against the scripted agent `tests/fixtures/acp_agent.py` on the
//! protocol `local` runtime.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use cookie_agent_protocol::{
    AcpSessionStart, ClientRunId, DisplayBlock, EventOrigin, EventPayload, Open,
    PersistedAssistantPart, RunId, RunOutcome, RunSelection, RunStartParams, SessionId, ToolSource,
    ToolTerminationOutcome,
};

use super::support::*;

mod background;
mod compaction;
mod delegate_choice;
mod lifecycle;
mod live_state;
mod rounds;
mod steering;
mod subagents;
mod titles;
mod wakes;
pub(super) mod window;
use crate::{Engine, EngineOptions};

fn origin() -> EventOrigin {
    EventOrigin::new("client:test").unwrap()
}

pub(super) fn fixture_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/acp_agent.py")
}

/// An engine whose `local` runtime hosts the scripted ACP agent as
/// `fixture` (`fixture`), started with `env`, and whose user layer
/// has the agent `documents` (file name, text).
pub(super) struct AcpFixture {
    pub(super) fixture: Fixture,
    log: PathBuf,
    _markers: PanicResistantTempDir,
}

impl AcpFixture {
    pub(super) fn engine(&self) -> &Engine {
        &self.fixture.engine
    }

    pub(super) fn workspace(&self) -> PathBuf {
        self.fixture
            .engine
            .inner
            .runtimes
            .local_workspace_root()
            .to_owned()
    }

    /// A path in the fixture's own directory, such as the file whose
    /// creation ends a background command (`background <path>`).
    pub(super) fn marker(&self, name: &str) -> PathBuf {
        self._markers.path().join(name)
    }

    /// The messages the agent received, in order.
    pub(super) fn received(&self) -> Vec<serde_json::Value> {
        // A line still being written has no newline yet.
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str(line).expect("logged message"))
            .collect()
    }

    pub(super) fn received_methods(&self) -> Vec<String> {
        self.received()
            .iter()
            .filter_map(|message| message.get("method").and_then(serde_json::Value::as_str))
            .map(str::to_owned)
            .collect()
    }
}

fn toml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap()
}

pub(super) async fn acp_fixture(env: &[(&str, &str)], documents: &[(&str, &str)]) -> AcpFixture {
    acp_fixture_with(env, documents, "").await
}

pub(super) async fn acp_fixture_with(
    env: &[(&str, &str)],
    documents: &[(&str, &str)],
    extra_config: &str,
) -> AcpFixture {
    let directory = private_tempdir();
    let markers = private_tempdir();
    let log = markers.path().join("received.jsonl");
    let user = directory.path().join("user");
    create_private_test_dir(&user);
    let agents = user.join("agents");
    create_private_test_dir(&agents);
    let mut variables = vec![(
        "ACP_FIXTURE_LOG".to_owned(),
        log.to_string_lossy().into_owned(),
    )];
    variables.extend(
        env.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    let env_table = variables
        .iter()
        .map(|(name, value)| format!("{name} = {}", toml_string(value)))
        .collect::<Vec<_>>()
        .join(", ");
    let config = format!(
        "{extra_config}\n[runtimes.local.acp.agents.fixture]\ncommand = [{}, {}]\nenv = {{ {env_table} }}\ndescription = \"Fixture agent\"\ntool_search = \"agent\"\n",
        toml_string(python_command()),
        toml_string(&fixture_script().to_string_lossy()),
    );
    write_private_test_file(&user.join("config.toml"), config);
    for (name, text) in documents {
        write_private_test_file(&agents.join(name), text);
    }
    let config = cookie_agent_config::load_from_user_root(Some(&user)).expect("configuration");
    let provider_store = directory.path().join("provider-store");
    create_private_test_dir(&provider_store);
    let manager = Arc::new(
        cookie_agent_models::ModelManager::new(
            config.runtime.providers.clone(),
            empty_catalog(),
            cookie_agent_models::provider_store::ProviderStore::open(provider_store)
                .expect("provider store"),
        )
        .expect("empty manager"),
    );
    let workspace = directory.path().join("workspace");
    create_private_test_dir(&workspace);
    let engine = Engine::open_async(EngineOptions {
        data_dir: directory.path().join("data"),
        cwd: workspace.clone(),
        config: config.clone(),
        model_manager: Arc::clone(&manager),
        runtimes: cookie_agent_runtime_api::RuntimeOptions {
            local: cookie_agent_runtime_api::LocalRuntime::Protocol(
                cookie_agent_coding_runtime::server::in_process_connector_with_options(
                    cookie_agent_coding_runtime::server::ServeOptions {
                        bridge_command: vec!["cookie-test-bridge".to_owned()],
                        ..Default::default()
                    },
                ),
            ),
            ..cookie_agent_runtime_api::RuntimeOptions::new(&workspace)
        },
    })
    .await
    .expect("engine with ACP agents");
    engine.register_base_layer().expect("the base layer");
    AcpFixture {
        fixture: Fixture {
            _directory: directory,
            engine,
            config,
            manager,
        },
        log,
        _markers: markers,
    }
}

pub(super) fn agent_id() -> cookie_agent_protocol::AgentId {
    cookie_agent_protocol::AgentId::new("fixture").unwrap()
}

pub(super) fn selection() -> RunSelection {
    RunSelection {
        agent: agent_id(),
        model: cookie_agent_protocol::acp_model_selection(&agent_id()),
        preset: None,
        acp_runtime: None,
    }
}

pub(super) async fn start(engine: &Engine, session: SessionId, key: &str, text: &str) -> RunId {
    engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new(key).unwrap(),
                selection: selection(),
                content: text.into(),
            },
            origin(),
        )
        .await
        .expect("run started")
        .run_id
}

/// Waits for `run` to end and returns how.
pub(super) async fn finished(engine: &Engine, session: SessionId, run: RunId) -> RunOutcome {
    let event = await_event(engine, session, "the run's end", |event| {
        event.run_id == Some(run) && matches!(event.payload, EventPayload::RunFinished { .. })
    })
    .await;
    match event.payload {
        EventPayload::RunFinished {
            outcome: Open::Known(outcome),
        } => outcome,
        other => panic!("unexpected {other:?}"),
    }
}

/// Runs one prompt `text` in `session` and returns how it ended.
pub(super) async fn turn(engine: &Engine, session: SessionId, key: &str, text: &str) -> RunOutcome {
    let run = start(engine, session, key, text).await;
    let outcome = finished(engine, session, run).await;
    wait_for_session_not_running(engine, session).await;
    outcome
}

pub(super) fn final_text(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::Completed { final_text, .. } => final_text.clone().unwrap_or_default(),
        other => panic!("the run did not complete: {other:?}"),
    }
}

pub(super) fn events(
    engine: &Engine,
    session: SessionId,
) -> Vec<cookie_agent_protocol::StoredEvent> {
    engine
        .inner
        .store
        .get(session)
        .unwrap()
        .log
        .events()
        .to_vec()
}

pub(super) fn session_starts(
    engine: &Engine,
    session: SessionId,
) -> Vec<cookie_agent_protocol::AcpSessionRecord> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::AcpSessionStarted { record } => Some(record),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_agent_is_registered_under_its_runtime() {
    let acp = acp_fixture(&[], &[]).await;
    let runtime = acp.engine().current_runtime();
    let descriptor = runtime
        .result
        .snapshot
        .agents
        .iter()
        .find(|agent| agent.id == agent_id())
        .expect("the agent is listed");
    assert_eq!(descriptor.description, "Fixture agent");
    assert!(descriptor.runnable_as_root);
    let place = descriptor.runtime.as_ref().expect("its runtime");
    assert_eq!(place.runtime_id.as_str(), "local");
    assert_eq!(place.agent.as_str(), "fixture");
    assert!(place.available);
    assert_eq!(descriptor.runtimes, std::slice::from_ref(place));
    assert_eq!(
        descriptor.resolved_fallback,
        [cookie_agent_protocol::acp_model_selection(&agent_id())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_renders_chunks_thoughts_tool_calls_a_plan_and_usage() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "work", "work").await;
    assert_eq!(final_text(&outcome), "Done.");
    let events = events(engine, session);
    let record = session_starts(engine, session)
        .pop()
        .expect("the ACP session");
    assert_eq!(record.how, AcpSessionStart::New);
    assert_eq!(record.runtime_id.as_str(), "local");
    assert_eq!(record.runtime_agent.as_str(), "fixture");
    assert_eq!(record.protocol_version, 2);
    assert_eq!(record.agent_info["name"], "fixture-agent");
    assert_eq!(
        Path::new(&record.cwd),
        cookie_agent_protocol::paths::canonicalize(&acp.workspace()).unwrap()
    );
    let turns = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelTurnCommitted {
                turn,
                resolved_model,
                ..
            } => {
                assert_eq!(resolved_model.selection.model.as_str(), "acp/fixture");
                Some(turn.content.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert!(matches!(
        &turns[0][..],
        [
            PersistedAssistantPart::Reasoning { text: thought, .. },
            PersistedAssistantPart::Text { text, .. },
            PersistedAssistantPart::ToolCall { id, .. },
        ] if thought == "planning" && text == "Editing." && id.as_str() == "call-edit"
    ));
    assert!(matches!(
        &turns[1][..],
        [PersistedAssistantPart::Text { text, .. }] if text == "Done."
    ));
    let start = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start } => Some(start.clone()),
            _ => None,
        })
        .expect("the tool call");
    assert_eq!(start.presentation.title.as_str(), "Edit notes.txt");
    assert!(matches!(
        start.presentation.tool.source.as_ref().and_then(Open::known),
        Some(ToolSource::Acp { agent, runtime_id })
            if *agent == agent_id() && runtime_id.as_str() == "local"
    ));
    let termination = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination } => Some(termination.clone()),
            _ => None,
        })
        .expect("the tool call's end");
    assert_eq!(termination.outcome, ToolTerminationOutcome::Completed);
    let result = termination.result.expect("its result");
    assert!(result.display.iter().any(|block| matches!(
        block,
        Open::Known(DisplayBlock::Diff(diff)) if diff.path == "/work/notes.txt" && diff.added == 1 && diff.removed == 1
    )));
    // Its diff names the file, as cookie's own edit shows: no link to it.
    assert!(
        !result
            .display
            .iter()
            .any(|block| matches!(block, Open::Known(DisplayBlock::Link { .. })))
    );
    let plan = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::AcpSessionUpdated { update } => update.plan.clone(),
            _ => None,
        })
        .expect("the plan");
    assert!(matches!(
        plan,
        Open::Known(DisplayBlock::Plan { entries }) if entries.len() == 2
            && entries[1].status == cookie_agent_protocol::PlanEntryStatus::InProgress
    ));
    let usage = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ModelUsageRecorded {
                usage,
                estimated_cost_pico_usd,
                ..
            } => Some((usage.clone(), *estimated_cost_pico_usd)),
            _ => None,
        })
        .expect("usage");
    assert_eq!(usage.0.input_tokens, Some(10));
    assert_eq!(usage.0.output_tokens, Some(5));
    assert_eq!(usage.1, Some(500_000_000_000));
    // The agent's context use, stored once as the run ended although
    // reported twice.
    let contexts = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::AcpSessionUpdated { update } => update.context,
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        contexts,
        [cookie_agent_protocol::AcpContextUsage {
            used: 1234,
            size: Some(200_000)
        }]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_starts_in_auto_mode_with_the_documents_config_and_commands() {
    let document = "---\ndescription: Fixture with settings\nmode: all\nacp:\n  config: { model: large, effort: high }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say hello").await;
    let set = acp
        .received()
        .into_iter()
        .filter(|message| message["method"] == "session/set_config_option")
        .map(|message| {
            (
                message["params"]["configId"].as_str().unwrap().to_owned(),
                message["params"]["value"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        set,
        [
            ("mode".to_owned(), "auto".to_owned()),
            ("model".to_owned(), "large".to_owned())
        ]
    );
    let events = events(engine, session);
    let options = events
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::AcpSessionUpdated { update } => update.options.clone(),
            _ => None,
        })
        .expect("the options");
    let current = |id: &str| {
        options
            .iter()
            .find(|option| option.id == id)
            .map(|option| option.current_value.clone())
    };
    assert_eq!(current("mode").as_deref(), Some("auto"));
    assert_eq!(current("model").as_deref(), Some("large"));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::Diagnostic { message, .. } if message.contains("option `effort`")
    )));
    let commands = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::AcpSessionUpdated { update } => update.commands.clone(),
            _ => None,
        })
        .expect("the commands");
    assert_eq!(commands[0].name, "review");
    assert_eq!(commands[0].input_hint.as_deref(), Some("what to review"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mode_option_starts_in_auto_and_an_option_can_be_set() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say hello").await;
    // A select's value goes as `type: id`.
    assert!(acp.received().iter().any(|message| {
        message["method"] == "session/set_config_option"
            && message["params"]["configId"] == "mode"
            && message["params"]["type"] == "id"
            && message["params"]["value"] == "auto"
    }));
    let result = engine
        .set_session_agent_option(cookie_agent_protocol::SessionAgentOptionSetParams {
            session,
            option_id: "mode".to_owned(),
            value: "plan".to_owned(),
        })
        .await
        .expect("option set");
    let mode = result
        .options
        .iter()
        .find(|option| option.id == "mode")
        .unwrap();
    assert_eq!(mode.current_value, "plan");
    let refused = engine
        .set_session_agent_option(cookie_agent_protocol::SessionAgentOptionSetParams {
            session,
            option_id: "model".to_owned(),
            value: "huge".to_owned(),
        })
        .await
        .expect_err("an unknown value is refused");
    assert!(refused.to_string().contains("no value `huge`"), "{refused}");
}

/// The current value of option `id` the session last recorded.
fn recorded_option(engine: &Engine, session: SessionId, id: &str) -> Option<String> {
    events(engine, session)
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::AcpSessionUpdated { update } => update.options.clone(),
            _ => None,
        })?
        .into_iter()
        .find(|option| option.id == id)
        .map(|option| option.current_value)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agents_own_mode_switch_moves_its_mode_option() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say hello").await;
    assert_eq!(
        recorded_option(engine, session, "mode").as_deref(),
        Some("auto")
    );
    turn(engine, session, "switch", "mode-switch plan").await;
    assert_eq!(
        recorded_option(engine, session, "mode").as_deref(),
        Some("plan")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_gets_back_the_options_it_had() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say hello").await;
    for (id, value) in [
        ("mode", "plan"),
        ("model", "large"),
        ("reasoning_effort", "high"),
        ("fast", "true"),
    ] {
        engine
            .set_session_agent_option(cookie_agent_protocol::SessionAgentOptionSetParams {
                session,
                option_id: id.to_owned(),
                value: value.to_owned(),
            })
            .await
            .expect("option set");
    }
    // The fixture resumes a session it no longer holds on its defaults, as
    // Codex does after its process restarts.
    stop_process(engine, session).await;
    turn(engine, session, "again", "say back").await;
    let starts = session_starts(engine, session);
    assert_eq!(starts[1].how, AcpSessionStart::Resumed);
    for (id, value) in [
        ("mode", "plan"),
        ("model", "large"),
        ("reasoning_effort", "high"),
        ("fast", "true"),
    ] {
        assert_eq!(
            recorded_option(engine, session, id).as_deref(),
            Some(value),
            "{id}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_auto_mode_the_agent_keeps_its_default() {
    let acp = acp_fixture(&[("ACP_FIXTURE_NO_AUTO", "1")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say hello").await;
    assert!(
        !acp.received_methods()
            .iter()
            .any(|method| method == "session/set_config_option")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_stop_reason_ends_the_run_as_acp_specifies() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    for (index, reason) in ["max_tokens", "max_turn_requests", "refusal"]
        .iter()
        .enumerate()
    {
        let outcome = turn(
            engine,
            session,
            &format!("stop-{index}"),
            &format!("stop {reason}"),
        )
        .await;
        assert!(
            matches!(&outcome, RunOutcome::Failed { error, .. } if error.as_str().contains(reason)),
            "{outcome:?}"
        );
    }
    let outcome = turn(engine, session, "stop-cancelled", "stop cancelled").await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    let outcome = turn(engine, session, "end", "say fine").await;
    assert_eq!(final_text(&outcome), "fine");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_error_fails_the_run_with_its_message() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "error", "error").await;
    assert!(
        matches!(&outcome, RunOutcome::Failed { error, .. } if error.as_str().contains("Authentication required")),
        "{outcome:?}"
    );
}

/// The moment an ACP run's `RunFinished` arrives (completed, failed, or
/// cancelled by the agent), a command that needs the session idle is
/// accepted: every other round a delete, which minds the engine's active
/// runs, and between them another run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_commands_are_accepted_the_moment_an_acp_run_ends() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let run_end = |event: &cookie_agent_protocol::EventSubscriptionMessage, run: RunId| match event
    {
        cookie_agent_protocol::EventSubscriptionMessage::Event { event }
            if event.run_id == Some(run) =>
        {
            match &event.payload {
                EventPayload::RunFinished {
                    outcome: Open::Known(outcome),
                } => Some(outcome.clone()),
                _ => None,
            }
        }
        _ => None,
    };
    for round in 0..60 {
        let session = engine.create_session(selection()).unwrap().session_id;
        let (_, mut live) = engine.subscribe(session, None).await.expect("subscribe");
        let (text, expected) = [
            ("say hi", "completed"),
            ("error", "failed"),
            ("stop cancelled", "cancelled"),
        ][round / 2 % 3];
        let first = start(engine, session, "first", text).await;
        let outcome = with_watchdog("the run's end", async {
            loop {
                let message = live.recv().await.expect("live subscription");
                if let Some(outcome) = run_end(&message, first) {
                    return outcome;
                }
            }
        })
        .await;
        let ended = match outcome {
            RunOutcome::Completed { .. } => "completed",
            RunOutcome::Failed { .. } => "failed",
            RunOutcome::Cancelled { .. } => "cancelled",
            other => panic!("round {round}: the run ended {other:?}"),
        };
        assert_eq!(ended, expected, "round {round}");
        if round % 2 == 1 {
            let tip = engine
                .inner
                .store
                .get(session)
                .unwrap()
                .log
                .last_event()
                .map_or(0, |event| event.seq);
            if let Err(error) = engine.delete_session(session, tip).await {
                panic!("round {round}: delete after a {ended} run was refused: {error:?}");
            }
            continue;
        }
        let next = engine
            .start_run(
                RunStartParams {
                    reset_fallback: false,
                    session,
                    client_run_id: ClientRunId::new("next").unwrap(),
                    selection: selection(),
                    content: "say again".into(),
                },
                origin(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!("round {round}: a run after a {ended} run was refused: {error:?}")
            })
            .run_id;
        with_watchdog("the next run's end", async {
            while run_end(&live.recv().await.expect("live subscription"), next).is_none() {}
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_roots_start_the_same_agent_separately_and_receive_their_own_replies() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let a = engine.create_session(selection()).unwrap().session_id;
    let b = engine.create_session(selection()).unwrap().session_id;
    let (one, two) = tokio::join!(
        turn(engine, a, "one", "say first"),
        turn(engine, b, "two", "say second")
    );
    assert_eq!(final_text(&one), "first");
    assert_eq!(final_text(&two), "second");
    assert_eq!(
        acp.received_methods()
            .iter()
            .filter(|m| *m == "initialize")
            .count(),
        2
    );
    assert!(matches!(
        turn(engine, a, "exit", "exit").await,
        RunOutcome::Failed { .. }
    ));
    assert_eq!(
        final_text(&turn(engine, b, "again", "say still").await),
        "still"
    );
    assert_eq!(session_starts(engine, b).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_interrupts_agent_startup_and_session_open() {
    for method in ["initialize", "session/new"] {
        let acp = acp_fixture(&[("ACP_FIXTURE_STALL", method)], &[]).await;
        let engine = acp.engine();
        let session = engine.create_session(selection()).unwrap().session_id;
        let run = start(engine, session, "stuck", "say hi").await;
        with_watchdog(method, async {
            while !acp.received_methods().iter().any(|m| m == method) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        engine.cancel_run(run, origin()).await.unwrap();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            finished(engine, session, run),
        )
        .await
        .expect("stop does not wait for the request timeout");
        assert!(matches!(outcome, RunOutcome::Cancelled { .. }));
        assert_eq!(acp_state_of(engine, session), (false, 0));
        assert_eq!(
            acp.received_methods().iter().any(|m| m == "session/new"),
            method == "session/new"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ignored_cancel_stops_only_its_roots_process_and_the_next_turn_resumes() {
    let markers = private_tempdir();
    let pid = markers.path().join("agent.pid");
    let acp = acp_fixture(&[("ACP_FIXTURE_PID_FILE", &pid.to_string_lossy())], &[]).await;
    let engine = acp.engine();
    let a = engine.create_session(selection()).unwrap().session_id;
    let b = engine.create_session(selection()).unwrap().session_id;
    turn(engine, b, "before", "say first").await;
    // This fixture prompt waits for a file, ignoring session/cancel.
    let run = start(
        engine,
        a,
        "stuck",
        &format!("picture-after {}", acp.marker("never").display()),
    )
    .await;
    await_event(engine, a, "the text before the image", |event| {
        matches!(event.payload, EventPayload::ModelOutputStarted { .. })
    })
    .await;
    engine.cancel_run(run, origin()).await.unwrap();
    assert!(matches!(
        finished(engine, a, run).await,
        RunOutcome::Cancelled { .. }
    ));
    wait_for_session_not_running(engine, a).await;
    assert_eq!(acp_state_of(engine, a), (false, 0));
    #[cfg(unix)]
    assert!(!running(&std::fs::read_to_string(pid).unwrap()));
    assert_eq!(
        final_text(&turn(engine, a, "again", "say back").await),
        "back"
    );
    assert_eq!(session_starts(engine, a)[1].how, AcpSessionStart::Resumed);
    assert_eq!(
        final_text(&turn(engine, b, "after", "say still").await),
        "still"
    );
    assert_eq!(session_starts(engine, b).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_process_exit_fails_the_run_with_its_stderr_and_the_next_turn_starts_again() {
    // The leader exits, but its sleeping child still holds stdout open.
    let markers = private_tempdir();
    let child = markers.path().join("child.pid");
    let acp = acp_fixture(
        &[("ACP_FIXTURE_CHILD_PID_FILE", &child.to_string_lossy())],
        &[],
    )
    .await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "exit", "exit").await;
    assert!(
        matches!(&outcome, RunOutcome::Failed { error, .. }
            if error.as_str().contains("status 3") && error.as_str().contains("fixture crashed on purpose")),
        "{outcome:?}"
    );
    #[cfg(unix)]
    assert!(!running(&std::fs::read_to_string(child).unwrap()));
    let outcome = turn(engine, session, "again", "say back").await;
    assert_eq!(final_text(&outcome), "back");
    let starts = session_starts(engine, session);
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[1].how, AcpSessionStart::Resumed);
    assert_eq!(starts[1].acp_session_id, starts[0].acp_session_id);
    engine.shutdown().await;
}

/// Stops the agent's process, as a daemon or runtime restart would.
pub(super) async fn stop_process(engine: &Engine, session: SessionId) {
    let process = engine
        .live_session(session)
        .expect("the agent runs")
        .process;
    engine.inner.acp.processes.stop(&process, "test").await;
}

/// The ACP sessions and bridges the engine holds for one cookie session.
fn acp_state_of(engine: &Engine, session: SessionId) -> (bool, usize) {
    let processes = &engine.inner.acp.processes;
    let live = processes.sessions.lock().unwrap().contains_key(&session);
    let bridges = processes
        .bridges
        .lock()
        .unwrap()
        .values()
        .filter(|bridge| bridge.binding.session == session)
        .count();
    (live, bridges)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_id_belongs_to_one_runtime_connection_and_one_live_session() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let a = engine.create_session(selection()).unwrap().session_id;
    let b = engine.create_session(selection()).unwrap().session_id;
    turn(engine, a, "first", "say one").await;
    turn(engine, b, "second", "say two").await;
    // As if B ran on a second instance of the same runtime, also with b1.
    {
        let mut bridges = engine.inner.acp.processes.bridges.lock().unwrap();
        let key = |session| {
            bridges
                .iter()
                .find(|(_, bridge)| bridge.binding.session == session)
                .unwrap()
                .0
                .clone()
        };
        let (runtime, epoch, id) = key(a);
        let other = key(b);
        let other = bridges.remove(&other).unwrap();
        bridges.insert((runtime, epoch + 1, id), other);
    }
    let call = "mcp call list_agents {}";
    assert!(final_text(&turn(engine, a, "call", call).await).ends_with("error: False"));
    let mut live = engine.live_session(a).unwrap();
    live.bridge = None;
    engine.remember_live(&live);
    assert!(final_text(&turn(engine, a, "stale", call).await).ends_with("error: True"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_session_open_releases_its_bridge() {
    let acp = acp_fixture(&[("ACP_FIXTURE_FAIL_NEW", "1")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    assert!(matches!(
        turn(engine, session, "fail", "say hi").await,
        RunOutcome::Failed { .. }
    ));
    assert_eq!(acp_state_of(engine, session), (false, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_process_and_a_paged_out_session_leave_no_acp_session_behind() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say one").await;
    assert_eq!(acp_state_of(engine, session), (true, 1));
    // A process stopped while idle takes its sessions and their bridges.
    stop_process(engine, session).await;
    assert_eq!(acp_state_of(engine, session), (false, 0));

    // Paging the session out ends its live ACP session; the next turn
    // resumes it.
    turn(engine, session, "second", "say two").await;
    assert_eq!(acp_state_of(engine, session), (true, 1));
    let evicted = engine
        .evict_idle_roots_with(std::time::Duration::ZERO)
        .await
        .expect("idle janitor pass");
    assert_eq!(evicted, vec![session]);
    assert_eq!(acp_state_of(engine, session), (false, 0));
    let outcome = turn(engine, session, "third", "say three").await;
    assert_eq!(final_text(&outcome), "three");
    let starts = session_starts(engine, session);
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[2].how, AcpSessionStart::Resumed);
    assert_eq!(starts[2].acp_session_id, starts[0].acp_session_id);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_speaks_another_acp_version_is_refused() {
    let acp = acp_fixture(&[("ACP_FIXTURE_VERSION", "3")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "first", "say one").await;
    assert!(
        matches!(&outcome, RunOutcome::Failed { error, .. }
            if error.as_str().contains("speaks ACP v3; cookie needs ACP v2 or v1")),
        "{outcome:?}"
    );
    let initialize = acp
        .received()
        .into_iter()
        .find(|message| message["method"] == "initialize")
        .unwrap();
    assert_eq!(initialize["params"]["protocolVersion"], 2);
    assert_eq!(initialize["params"]["info"]["name"], "cookie-agent");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_takes_a_system_prompt_gets_the_context_there_and_again_on_resume() {
    let document = "---\ndescription: Fixture with a body\nmode: all\nacp: {}\ntool_groups: { \"*\": off }\n---\nYou review changes.\n";
    let acp = acp_fixture(
        &[("ACP_FIXTURE_SYSTEM_PROMPT", "1")],
        &[("fixture.md", document)],
    )
    .await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let first = turn(engine, session, "first", "echo").await;
    assert_eq!(final_text(&first), "echo", "the prompt is the input alone");
    let system_prompt = |method: &str| {
        acp.received()
            .into_iter()
            .rev()
            .find(|message| message["method"] == method)
            .map(|message| message["params"]["systemPrompt"].clone())
            .expect("sent")
    };
    let sent = system_prompt("session/new");
    assert_eq!(sent["mode"], "append");
    let parts = sent["content"].as_array().expect("text blocks");
    assert!(parts.iter().all(|part| part["type"] == "text"));
    assert_eq!(parts[0]["text"], "You review changes.\n", "the body leads");
    assert!(parts.iter().any(|part| {
        part["text"]
            .as_str()
            .unwrap()
            .contains("builtin_tools=\"true\"")
    }));
    // On the record, so the user sees it.
    assert!(events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::AcpSessionUpdated { update }
            if update.prompt_context.as_ref().is_some_and(|context| context.len() == parts.len())
                && update.prompt_context_system_prompt == Some(true)
    )));
    stop_process(engine, session).await;
    let again = turn(engine, session, "again", "echo").await;
    assert_eq!(final_text(&again), "echo");
    assert_eq!(
        session_starts(engine, session)[1].how,
        AcpSessionStart::Resumed
    );
    assert_eq!(system_prompt("session/resume"), sent, "the same context");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_title_that_repeats_the_first_prompts_context_names_nothing() {
    let document =
        "---\ndescription: Fixture with a body\nmode: all\nacp: {}\n---\nYou review changes.\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "title-first").await;
    let title = |engine: &Engine| {
        let projection = engine.inner.store.get(session).unwrap();
        projection
            .meta
            .title
            .as_ref()
            .map(|title| title.as_str().to_owned())
    };
    assert_eq!(
        title(engine),
        None,
        "the agent named the session after cookie's context"
    );
    // With the context in a system prompt, the first text is the user's.
    let acp = acp_fixture(
        &[("ACP_FIXTURE_SYSTEM_PROMPT", "1")],
        &[("fixture.md", document)],
    )
    .await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "title-first").await;
    let projection = engine.inner.store.get(session).unwrap();
    assert_eq!(
        projection.meta.title.as_ref().map(|title| title.as_str()),
        Some("title-first")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_session_is_replaced_and_the_session_is_told() {
    // Every tool hidden: the first prompt carries no tool instructions.
    let document = "---\ndescription: Fixture with a body\nmode: all\nacp: {}\ntool_groups: { \"*\": off }\n---\nYou review changes.\n";
    let acp = acp_fixture(&[("ACP_FIXTURE_LOST", "1")], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let first = turn(engine, session, "first", "echo").await;
    assert!(final_text(&first).starts_with("You review changes.\n | "));
    let second = turn(engine, session, "second", "echo").await;
    assert_eq!(
        final_text(&second),
        "echo",
        "the body goes with the first prompt only"
    );
    stop_process(engine, session).await;
    let third = turn(engine, session, "third", "echo").await;
    assert!(
        final_text(&third).starts_with("You review changes.\n | "),
        "a new ACP session gets the body again"
    );
    assert!(
        final_text(&third).contains("builtin_tools=\"true\""),
        "and the machines, though every tool is hidden"
    );
    let starts = session_starts(engine, session);
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[1].how, AcpSessionStart::New);
    assert_ne!(starts[1].acp_session_id, starts[0].acp_session_id);
    assert!(events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::Diagnostic { message, .. } if message.contains("could not resume")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_requests_are_decided_by_the_mapped_rules() {
    let document = "---\ndescription: Fixture with rules\nmode: all\nacp: {}\npermissions:\n  bash: { \"git *\": allow, \"*\": deny }\n  read: { \"${workspace_dir}/*\": allow, \"*\": deny }\n  web_fetch: deny\n  mcp: { \"exa_*\": allow, \"*\": deny }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let workspace = cookie_agent_protocol::paths::canonicalize(&acp.workspace()).unwrap();
    let inside = workspace.join("notes.txt");
    for (index, (command, expected)) in [
        (
            "permission execute git status".to_owned(),
            "permission: yes",
        ),
        (
            "permission execute rm -rf build".to_owned(),
            "permission: no",
        ),
        (
            format!("permission read {}", inside.display()),
            "permission: yes",
        ),
        ("permission read /etc/passwd".to_owned(), "permission: no"),
        (
            "permission fetch https://example.com".to_owned(),
            "permission: no",
        ),
        // Its own MCP servers' tools, by cookie's MCP naming.
        (
            "permission-tool other mcp__exa__web_search".to_owned(),
            "permission: yes",
        ),
        ("permission-mcp exa search".to_owned(), "permission: yes"),
        (
            "permission-tool other mcp__github__create_issue".to_owned(),
            "permission: no",
        ),
        (
            "permission-tool other create_issue (github MCP Server)".to_owned(),
            "permission: no",
        ),
        // Cookie's own tools: decided by the rules of the call itself.
        (
            "permission-tool other mcp__cookie__memory_search".to_owned(),
            "permission: yes",
        ),
        (
            "permission-mcp cookie cron_list".to_owned(),
            "permission: yes",
        ),
        // A command that merely names one of cookie's tools is a command.
        (
            "permission-tool execute mcp__cookie__memory_search".to_owned(),
            "permission: no",
        ),
        ("permission think deeply".to_owned(), "permission: yes"),
    ]
    .into_iter()
    .enumerate()
    {
        let outcome = turn(engine, session, &format!("ask-{index}"), &command).await;
        assert_eq!(final_text(&outcome), expected, "{command}");
    }
    let chosen = acp
        .received()
        .into_iter()
        .filter_map(|message| {
            message["result"]["outcome"]["optionId"]
                .as_str()
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    assert!(
        chosen
            .iter()
            .all(|option| option == "yes" || option == "no"),
        "{chosen:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unmapped_kind_asks_and_the_approval_answers_it() {
    // Even rules that allow everything leave these to the approval flow.
    let document = "---\ndescription: Fixture allowing all\nmode: all\nacp: {}\npermissions:\n  bash: allow\n  mcp: allow\n  other: allow\n  switch_mode: allow\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    for (index, command) in [
        "permission switch_mode plan",
        "permission-tool other Summon the build",
        "permission-tool fly Somewhere new",
    ]
    .into_iter()
    .enumerate()
    {
        let run = start(engine, session, &format!("ask-{index}"), command).await;
        let approval = wait_for_escalated_approval(engine, session).await;
        let resources = approval.request.operation().resources();
        assert_eq!(resources.len(), 1, "{command}");
        assert!(
            matches!(resources[0].capability.as_str(), "switch_mode" | "other"),
            "{command}: {}",
            resources[0].capability.as_str()
        );
        approve_once(engine, &approval, &format!("approve-{index}")).await;
        let outcome = finished(engine, session, run).await;
        assert_eq!(final_text(&outcome), "permission: yes", "{command}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_answers_a_pending_permission_request_cancelled() {
    let document =
        "---\ndescription: Fixture that asks\nmode: all\nacp: {}\npermissions:\n  bash: ask\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "ask", "ask-wait execute make deploy").await;
    wait_for_escalated_approval(engine, session).await;
    engine.cancel_run(run, origin()).await.expect("cancel");
    let outcome = finished(engine, session, run).await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    let received = acp.received();
    assert!(
        received
            .iter()
            .any(|message| message["method"] == "session/cancel")
    );
    assert!(
        received
            .iter()
            .any(|message| message["outcome"] == "cancelled")
    );
    let terminations = events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ToolCallTerminated { termination } => Some(termination.outcome),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(terminations, [ToolTerminationOutcome::Cancelled]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agents_title_names_the_session() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "title", "title Refactor the parser").await;
    let projection = engine.inner.store.get(session).unwrap();
    assert_eq!(
        projection.meta.title.as_ref().map(|title| title.as_str()),
        Some("Refactor the parser")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_its_runtime_attached_a_session_or_run_is_refused() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let refused = engine
        .create_session_attached(selection(), &[])
        .expect_err("no runtime that offers it");
    assert_eq!(
        refused.to_string(),
        "`fixture` needs a runtime that offers it attached: local"
    );
    // A session that detached it cannot start a run with it.
    let session = engine.create_session(selection()).unwrap().session_id;
    let local = engine
        .session_runtimes(session)
        .unwrap()
        .into_iter()
        .find(|attachment| attachment.runtime_id.as_str() == "local")
        .unwrap();
    engine
        .detach_runtime(session, local.name, origin())
        .await
        .unwrap();
    let refused = engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new("detached").unwrap(),
                selection: selection(),
                content: "say hi".into(),
            },
            origin(),
        )
        .await
        .expect_err("refused before the run starts");
    assert!(
        refused
            .to_string()
            .contains("needs a runtime that offers it attached: local"),
        "{refused}"
    );
    assert!(
        !events(engine, session)
            .iter()
            .any(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bridge_lists_cookies_tools_without_the_hidden_ones() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "list", "mcp list").await;
    let listed = final_text(&outcome);
    assert!(listed.starts_with("tools: "), "{listed}");
    let tools = listed["tools: ".len()..].split(',').collect::<Vec<_>>();
    // By default only `web_fetch` is hidden: cookie's coding tools reach
    // every machine, the agent's own included.
    assert!(!tools.contains(&"web_fetch"), "{tools:?}");
    for offered in ["read", "write", "edit", "bash"] {
        assert!(tools.contains(&offered), "{offered} missing from {tools:?}");
    }
    // Nothing is deferred: the deferrable built-in groups come in full, and
    // there is no loader tool (deferred tools in cookie, section 9).
    assert!(tools.contains(&"memory_read"), "{tools:?}");
    assert!(!tools.contains(&"tool_search"), "{tools:?}");

    let document = "---\ndescription: Fixture that sees all\nmode: all\nacp: {}\npermissions:\n  read: { \"${workspace_dir}/*\": allow }\n  bash: deny\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "list", "mcp list").await;
    let listed = final_text(&outcome);
    let tools = listed["tools: ".len()..].split(',').collect::<Vec<_>>();
    assert!(tools.contains(&"read"), "{tools:?}");
    assert!(!tools.contains(&"web_fetch"), "{tools:?}");
    assert!(!tools.contains(&"bash"), "denied by the rules: {tools:?}");
    let file = acp.workspace().join("notes.txt");
    std::fs::write(&file, "bridged content\n").unwrap();
    let call = format!(
        "mcp call read {}",
        serde_json::json!({"path": file.to_string_lossy()})
    );
    let outcome = turn(engine, session, "call", &call).await;
    let answer = final_text(&outcome);
    assert!(answer.contains("bridged content"), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");
    let outcome = turn(
        engine,
        session,
        "hidden",
        "mcp call web_fetch {\"url\": \"https://example.com\"}",
    )
    .await;
    assert!(final_text(&outcome).ends_with("error: True"));
}

/// The approvals `session` has had, in order.
fn requested_approvals(
    engine: &Engine,
    session: SessionId,
) -> Vec<cookie_agent_protocol::ApprovalRequest> {
    engine
        .inner
        .store
        .log(session)
        .unwrap()
        .event_snapshot()
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ApprovalRequested { request } => Some(request.clone()),
            _ => None,
        })
        .collect()
}

/// The tool calls started in `session`, by ID, with their tool's name.
fn started_calls(
    engine: &Engine,
    session: SessionId,
) -> Vec<(cookie_agent_protocol::ToolCallId, String)> {
    engine
        .inner
        .store
        .log(session)
        .unwrap()
        .event_snapshot()
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start } => Some((
                start.tool_call_id,
                start.presentation.tool.name.as_str().to_owned(),
            )),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agents_runtime_tools_take_machine_from_the_first_machine() {
    // No `global` and one machine: a model's tools would not be routed, an
    // ACP agent's are, so a list fetched now stays true as machines come.
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine
        .create_session_with_permissions(
            selection(),
            None,
            Vec::new(),
            crate::SessionRuntimes {
                runtimes: Some(vec![crate::SessionRuntimeRequest {
                    runtime_id: "local".to_owned(),
                    capability: Some("coding".to_owned()),
                    workspace: Some(acp.workspace()),
                }]),
                global: false,
                cwd: None,
            },
        )
        .await
        .unwrap()
        .session_id;
    assert!(engine.routing_machines(session).unwrap().is_some());
    // A call on the agent's own machine runs: nothing refuses it.
    let call = format!(
        "mcp call bash {}",
        serde_json::json!({"command": "echo on-the-host"})
    );
    let answer = final_text(&turn(engine, session, "host", &call).await);
    assert!(answer.contains("on-the-host"), "{answer}");
}

/// A session of the agent hosted on `local` with `labpc`, a second runtime
/// that offers it, attached at the returned directory.
async fn session_with_labpc(acp: &AcpFixture) -> (SessionId, PanicResistantTempDir) {
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let elsewhere = private_tempdir();
    engine
        .attach_runtime(
            session,
            "labpc",
            None,
            Some(elsewhere.path().to_owned()),
            origin(),
        )
        .await
        .expect("labpc attaches");
    (session, elsewhere)
}

/// Pins `labpc` to a machine of its own, and returns that machine's name.
async fn labpc_on_its_own_machine(engine: &Engine) -> String {
    engine
        .assign_machine(
            cookie_agent_protocol::RuntimeId::new("labpc").unwrap(),
            cookie_agent_protocol::MachineName::new("labpc").unwrap(),
        )
        .await
        .expect("labpc gets its own machine");
    "labpc".to_owned()
}

/// The last `components` of `path`, as a shell's `pwd` ends: bash on Windows
/// names a directory its own way (`/tmp/...`), but ends with the same names.
/// A temporary directory's random name makes this unique enough to tell.
fn shell_path_end(path: &std::path::Path, components: usize) -> String {
    let names = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names[names.len() - components..].join("/")
}

fn bash_call(verb: &str, command: &str, machine: Option<&str>) -> String {
    let mut arguments = serde_json::json!({"command": command});
    if let Some(machine) = machine {
        arguments["machine"] = serde_json::json!(machine);
    }
    format!("mcp {verb} bash {arguments}")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridged_call_runs_on_the_machine_it_names() {
    let document = "---\ndescription: Fixture with bash\nmode: all\nacp: {}\npermissions:\n  bash: allow\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let (stop, served) = dial_in(&acp, "labpc", "fixture").await;
    let (session, elsewhere) = session_with_labpc(&acp).await;
    let here = shell_path_end(&acp.workspace(), 2);
    let there = shell_path_end(elsewhere.path(), 1);

    // Two attachments on one machine: the first answers for it.
    let answer = final_text(&turn(engine, session, "same", &bash_call("call", "pwd", None)).await);
    assert!(answer.contains(&here), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");

    let labpc = labpc_on_its_own_machine(engine).await;
    let local = engine.runtime_machine("local").unwrap().to_string();
    let tools = final_text(&turn(engine, session, "list", "mcp list").await);
    assert!(
        tools.split(',').any(|tool| tool.ends_with("bash")),
        "{tools}"
    );
    assert!(!tools.contains("labpc_"), "one routed tool: {tools}");

    // A call naming a machine runs there, whichever way the agent makes it.
    let answer = final_text(
        &turn(
            engine,
            session,
            "there",
            &bash_call("call", "pwd", Some(&labpc)),
        )
        .await,
    );
    assert!(answer.contains(&there), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");
    let answer = final_text(
        &turn(
            engine,
            session,
            "asked",
            &bash_call("ask", "pwd", Some(&labpc)),
        )
        .await,
    );
    assert!(answer.starts_with("permission: yes"), "{answer}");
    assert!(answer.contains(&there), "{answer}");
    // The host's machine is reached by its name or by naming none.
    let answer = final_text(
        &turn(
            engine,
            session,
            "here",
            &bash_call("call", "pwd", Some(&local)),
        )
        .await,
    );
    assert!(answer.contains(&here), "{answer}");
    let answer = final_text(&turn(engine, session, "plain", &bash_call("call", "pwd", None)).await);
    assert!(answer.contains(&here), "{answer}");

    // The row names where the call ran.
    let runtimes = events(engine, session)
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start }
                if start.presentation.tool.name.as_str() == "bash" =>
            {
                match &start.presentation.tool.source {
                    Some(Open::Known(ToolSource::Runtime { runtime_id, .. })) => {
                        Some(runtime_id.to_string())
                    }
                    other => panic!("not a runtime's tool: {other:?}"),
                }
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(runtimes, ["local", "labpc", "labpc", "local", "local"]);

    // A machine that does not offer it fails with where it is offered, and
    // nothing runs.
    let answer = final_text(
        &turn(
            engine,
            session,
            "nowhere",
            &bash_call("call", "pwd", Some("nowhere")),
        )
        .await,
    );
    assert!(answer.ends_with("error: True"), "{answer}");
    assert!(answer.contains("`bash` is not on `nowhere`"), "{answer}");
    assert!(
        answer.contains(&labpc) && answer.contains(&local),
        "{answer}"
    );

    stop.cancel();
    served.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_for_a_machine_governs_a_bridged_call_routed_there() {
    let document = "---\ndescription: Fixture with bash\nmode: all\nacp: {}\npermissions:\n  bash: allow\n  bash@labpc: deny\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let (stop, served) = dial_in(&acp, "labpc", "fixture").await;
    let (session, elsewhere) = session_with_labpc(&acp).await;
    let labpc = labpc_on_its_own_machine(engine).await;
    let there = cookie_agent_protocol::paths::canonicalize(elsewhere.path()).unwrap();

    let refused = final_text(
        &turn(
            engine,
            session,
            "there",
            &bash_call("call", "pwd", Some(&labpc)),
        )
        .await,
    );
    assert!(refused.ends_with("error: True"), "{refused}");
    assert!(!refused.contains(&*there.to_string_lossy()), "{refused}");
    let here = final_text(
        &turn(
            engine,
            session,
            "here",
            &bash_call("call", "echo on-the-host", None),
        )
        .await,
    );
    assert!(here.contains("on-the-host"), "{here}");

    stop.cancel();
    served.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridged_call_runs_unless_a_deny_rule_matches() {
    // The call has passed the harness's own check: cookie's rules only
    // refuse it, and an `ask` lets it run without an approval.
    let document = "---\ndescription: Fixture with bash\nmode: all\nacp: {}\ntool_groups: { web: on }\npermissions:\n  bash: { \"rm *\": deny, \"*\": ask }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let call = format!(
        "mcp call bash {}",
        serde_json::json!({"command": "echo asked-nobody"})
    );
    let answer = final_text(&turn(engine, session, "ask-rule", &call).await);
    assert!(answer.contains("asked-nobody"), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");
    let call = format!(
        "mcp call bash {}",
        serde_json::json!({"command": "rm -rf build"})
    );
    let answer = final_text(&turn(engine, session, "deny-rule", &call).await);
    assert!(answer.ends_with("error: True"), "{answer}");
    // The agent reads the denial as a model does: the rule and what it
    // denies, never the recorded JSON.
    assert!(!answer.contains("tool_denied"), "{answer}");
    assert!(answer.contains("rm -rf build"), "{answer}");
    assert!(answer.contains("`bash: rm *`"), "{answer}");
    assert!(requested_approvals(engine, session).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_cookies_tool_is_decided_on_the_calls_own_row() {
    let document = "---\ndescription: Fixture with bash\nmode: all\nacp: {}\ntool_groups: { web: on }\npermissions:\n  bash: { \"echo *\": allow, \"rm *\": deny, \"*\": ask }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let ask = |command: &str| format!("mcp ask bash {}", serde_json::json!({"command": command}));
    // `allow` and `deny` answer without an approval.
    let answer = final_text(&turn(engine, session, "allowed", &ask("echo from-request")).await);
    assert!(answer.starts_with("permission: yes"), "{answer}");
    assert!(answer.contains("from-request"), "{answer}");
    let answer = final_text(&turn(engine, session, "denied", &ask("rm -rf build")).await);
    assert_eq!(answer, "permission: no");
    assert!(requested_approvals(engine, session).is_empty());
    // Each request started one row of cookie's `bash`, and the call took
    // the allowed one over.
    let rows = started_calls(engine, session);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|(_, tool)| tool == "bash"), "{rows:?}");

    // The rest asks, on that row.
    let run = start(engine, session, "asked", &ask("ls")).await;
    let approval = wait_for_escalated_approval(engine, session).await;
    let rows = started_calls(engine, session);
    assert_eq!(
        rows.last().map(|(id, _)| *id),
        Some(approval.request.tool_call_id())
    );
    approve_once(engine, &approval, "approve-ls").await;
    let answer = final_text(&finished(engine, session, run).await);
    assert!(answer.starts_with("permission: yes"), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");
    assert_eq!(started_calls(engine, session).len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejections_note_is_steered_into_the_agents_turn() {
    let document =
        "---\ndescription: Fixture that asks\nmode: all\nacp: {}\npermissions:\n  bash: ask\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "ask", "permission execute make deploy").await;
    let approval = wait_for_escalated_approval(engine, session).await;
    let request_revision = serde_json::to_value(&approval.request).unwrap()["revision"]
        .as_u64()
        .unwrap();
    engine
        .approval_respond(
            cookie_agent_protocol::ApprovalRespondParams {
                session_rule: None,
                session,
                approval_id: approval.request.approval_id(),
                request_revision,
                operation_fingerprint: approval.request.operation_fingerprint().clone(),
                client_response_id: cookie_agent_protocol::ClientResponseId::new("reject-note")
                    .unwrap(),
                decision: cookie_agent_protocol::ApprovalUserDecision::Reject,
                feedback: Some(cookie_agent_protocol::ApprovalFeedback {
                    message: cookie_agent_protocol::SafeErrorMessage::new(
                        "use the staging target".to_owned(),
                    )
                    .unwrap(),
                }),
                agent_option: None,
            },
            origin(),
        )
        .await
        .unwrap();
    finished(engine, session, run).await;
    wait_for_session_not_running(engine, session).await;
    let steered = engine
        .inner
        .store
        .log(session)
        .unwrap()
        .event_snapshot()
        .iter()
        .any(|event| {
            matches!(&event.payload, EventPayload::UserInputSubmitted { .. })
                && serde_json::to_string(&event.payload)
                    .unwrap()
                    .contains("use the staging target")
        });
    assert!(steered, "the note reached the session as input");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agents_approval_answers_with_the_option_the_user_chose() {
    let document =
        "---\ndescription: Fixture that asks\nmode: all\nacp: {}\npermissions:\n  bash: ask\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "ask", "permission execute make deploy").await;
    let approval = wait_for_escalated_approval(engine, session).await;
    let offered = approval
        .request
        .agent_options()
        .iter()
        .map(|option| (option.option_id.as_str(), option.kind.allows()))
        .collect::<Vec<_>>();
    assert_eq!(
        offered,
        [
            ("yes-always", true),
            ("yes", true),
            ("no", false),
            ("no-always", false)
        ]
    );
    // Its own reason for asking comes with it.
    assert!(
        approval
            .request
            .agent_reason()
            .is_some_and(|reason| reason.contains("make deploy"))
    );
    let respond = |decision, option: &str, key: &str| {
        let approval = approval.clone();
        let option = option.to_owned();
        let key = key.to_owned();
        async move {
            let request_revision = serde_json::to_value(&approval.request).unwrap()["revision"]
                .as_u64()
                .unwrap();
            engine
                .approval_respond(
                    cookie_agent_protocol::ApprovalRespondParams {
                        session_rule: None,
                        session,
                        approval_id: approval.request.approval_id(),
                        request_revision,
                        operation_fingerprint: approval.request.operation_fingerprint().clone(),
                        client_response_id: cookie_agent_protocol::ClientResponseId::new(key)
                            .unwrap(),
                        decision,
                        feedback: None,
                        agent_option: Some(option),
                    },
                    origin(),
                )
                .await
        }
    };
    // An option must agree with the decision, and be one the agent offered.
    assert!(
        respond(
            cookie_agent_protocol::ApprovalUserDecision::Reject,
            "yes",
            "mismatch"
        )
        .await
        .is_err()
    );
    assert!(
        respond(
            cookie_agent_protocol::ApprovalUserDecision::ApproveOnce,
            "maybe",
            "unknown"
        )
        .await
        .is_err()
    );
    respond(
        cookie_agent_protocol::ApprovalUserDecision::ApproveOnce,
        "yes-always",
        "always",
    )
    .await
    .unwrap();
    assert_eq!(
        final_text(&finished(engine, session, run).await),
        "permission: yes-always"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agents_approval_is_the_users_in_any_tree_mode() {
    let document =
        "---\ndescription: Fixture that asks\nmode: all\nacp: {}\npermissions:\n  bash: ask\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    for (index, mode) in [
        cookie_agent_protocol::PermissionMode::Yolo,
        cookie_agent_protocol::PermissionMode::AutoApproveY,
    ]
    .into_iter()
    .enumerate()
    {
        engine
            .set_permission_mode(session, mode, origin())
            .await
            .unwrap();
        let run = start(
            engine,
            session,
            &format!("ask-{index}"),
            "permission execute make deploy",
        )
        .await;
        let approval = wait_for_escalated_approval(engine, session).await;
        approve_once(engine, &approval, &format!("approve-{index}")).await;
        assert_eq!(
            final_text(&finished(engine, session, run).await),
            "permission: yes",
            "{mode:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridged_call_of_a_streaming_tool_returns_its_output() {
    // `bash` streams its output: a bridged call captures it as a model's
    // call does, rather than as nested dispatch, which takes single output
    // only.
    let document = "---\ndescription: Fixture with bash\nmode: all\nacp: {}\ntool_groups: { web: on }\npermissions:\n  bash: allow\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let call = format!(
        "mcp call bash {}",
        serde_json::json!({"command": "echo bridged-out"})
    );
    let answer = final_text(&turn(engine, session, "bash", &call).await);
    assert!(answer.contains("bridged-out"), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bridge_tells_the_agent_once_when_its_tool_list_changes() {
    let document = "---\ndescription: Fixture that reads\nmode: all\nacp: {}\npermissions:\n  read: { \"${workspace_dir}/*\": allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let tools = |listed: String| {
        listed["tools: ".len()..]
            .split(',')
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let deny = |action: cookie_agent_protocol::PermissionAction| async move {
        engine
            .set_session_permission(
                session,
                &action,
                None,
                cookie_agent_protocol::WildcardPattern::new("*").unwrap(),
                cookie_agent_protocol::PermissionEffect::Deny,
            )
            .await
            .unwrap();
    };
    let listed = tools(final_text(&turn(engine, session, "list", "mcp list").await));
    assert!(listed.iter().any(|tool| tool == "cron_list"), "{listed:?}");
    assert!(listed.iter().any(|tool| tool == "bash"), "{listed:?}");
    // An unchanged list is not announced.
    assert_eq!(
        final_text(&turn(engine, session, "same", "mcp notices").await),
        "notices:  listChanged: True"
    );

    // A list changed during a bridged call is announced before the call's
    // result (request 3), and not again as the next turn starts. The
    // agent's request to make the call, a write outside the workspace,
    // waits on its approval while the session turns the `cron` group off.
    let outside = acp.workspace().parent().unwrap().join("outside.txt");
    let call = format!(
        "mcp ask write {}",
        serde_json::json!({"path": outside.to_string_lossy(), "content": "x"})
    );
    let run = start(engine, session, "call", &call).await;
    let approval = wait_for_escalated_approval(engine, session).await;
    engine
        .set_session_tools(
            session,
            cookie_agent_protocol::ToolExposure {
                tool_groups: vec![cookie_agent_protocol::ToolGroupRule {
                    selector: "cron".parse().unwrap(),
                    state: cookie_agent_protocol::ToolGroupState::Off,
                    from_project: false,
                }],
                skills: Vec::new(),
            },
        )
        .await
        .unwrap();
    approve_once(engine, &approval, "approve-write").await;
    let answer = final_text(&finished(engine, session, run).await);
    assert!(answer.ends_with("error: False"), "{answer}");
    wait_for_session_not_running(engine, session).await;
    assert_eq!(
        final_text(&turn(engine, session, "after-call", "mcp notices").await),
        "notices: notifications/tools/list_changed@3 listChanged: True"
    );
    let relisted = tools(final_text(
        &turn(engine, session, "relist", "mcp list").await,
    ));
    assert!(
        !relisted.iter().any(|tool| tool == "cron_list"),
        "{relisted:?}"
    );

    // One made between turns is announced as the next turn starts, before
    // the agent's first request (4), once until it fetches the list again.
    deny(cookie_agent_protocol::PermissionAction::BASH).await;
    assert_eq!(
        final_text(&turn(engine, session, "changed", "mcp notices").await),
        "notices: notifications/tools/list_changed@4 listChanged: True"
    );
    assert_eq!(
        final_text(&turn(engine, session, "once", "mcp notices").await),
        "notices:  listChanged: True"
    );
    let relisted = tools(final_text(
        &turn(engine, session, "relist-2", "mcp list").await,
    ));
    assert!(!relisted.iter().any(|tool| tool == "bash"), "{relisted:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_of_cookies_tools_shows_once_as_cookies_own() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let starts = |engine: &Engine| {
        events(engine, session)
            .into_iter()
            .filter_map(|event| match event.payload {
                EventPayload::ToolCallStarted { start } => Some(start),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // The agent reports its MCP call, then makes it through the bridge:
    // one call, cookie's, not the agent's `mcp__cookie__list_agents` too.
    let outcome = turn(engine, session, "echo", "mcp echo list_agents {}").await;
    assert!(
        final_text(&outcome).ends_with("error: False"),
        "{}",
        final_text(&outcome)
    );
    let shown = starts(engine);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].presentation.tool.published_name, "list_agents");
    assert!(
        !matches!(
            shown[0]
                .presentation
                .tool
                .source
                .as_ref()
                .and_then(Open::known),
            Some(ToolSource::Acp { .. })
        ),
        "{:?}",
        shown[0].presentation.tool.source
    );
    // A call that fails before it reaches cookie shows as the agent's,
    // with its error.
    let outcome = turn(engine, session, "miss", "mcp miss memory_read").await;
    assert_eq!(final_text(&outcome), "missed");
    let shown = starts(engine);
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(matches!(
        shown[1]
            .presentation
            .tool
            .source
            .as_ref()
            .and_then(Open::known),
        Some(ToolSource::Acp { .. })
    ));
    assert_eq!(
        shown[1].presentation.tool.published_name,
        "mcp__cookie__memory_read"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_records_the_tools_the_bridge_offers_for_the_clients() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let listed = final_text(&turn(engine, session, "list", "mcp list").await);
    turn(engine, session, "again", "say hello").await;
    let published = events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ModelToolsPublished { tool_names, .. } => Some(tool_names),
            _ => None,
        })
        .collect::<Vec<_>>();
    // Once, as the bridge lists them: the hidden `web_fetch` left out.
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(
        published[0].join(","),
        listed["tools: ".len()..],
        "{listed}"
    );
    assert!(!published[0].iter().any(|tool| tool == "web_fetch"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agent_takes_a_delegated_subagent_run() {
    let document = "---\ndescription: Fixture that delegates\nmode: all\nacp: {}\npermissions:\n  subagent: { fixture: allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let call = format!(
        "mcp call delegate_subagent {}",
        serde_json::json!({
            "description": "Child turn",
            "prompt": "say from the child",
            "agent": "fixture",
        })
    );
    let outcome = turn(engine, session, "delegate", &call).await;
    let answer = final_text(&outcome);
    assert!(answer.contains("from the child"), "{answer}");
    assert!(answer.ends_with("error: False"), "{answer}");
    let starts = acp
        .received()
        .into_iter()
        .filter(|message| message["method"] == "session/new")
        .count();
    assert_eq!(
        starts, 2,
        "the parent and the child each have an ACP session"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_delegation_rejects_inherited_context_without_creating_a_child() {
    let document = "---\ndescription: Fixture that delegates\nmode: all\nacp: {}\npermissions:\n  subagent: { fixture: allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let call = format!(
        "mcp call delegate_subagent {}",
        serde_json::json!({
            "description": "Child turn",
            "prompt": "say from the child",
            "agent": "fixture",
            "background": true,
            "inherit_context": true,
        })
    );
    let outcome = turn(engine, session, "delegate", &call).await;
    let answer = final_text(&outcome);
    assert!(answer.ends_with("error: True"), "{answer}");
    assert!(
        answer.contains("ACP agents cannot inherit contexts"),
        "{answer}"
    );
    assert!(answer.contains("file or machine references"), "{answer}");
    assert!(engine.children(session).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_with_an_acp_agent_is_refused_while_its_runtime_is_away() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let template = engine
        .inner
        .runtimes
        .dial_in_template("labpc")
        .expect("dial-in template");
    let (daemon, runtime) = cookie_agent_protocol::in_process_pair(64);
    let stop = tokio_util::sync::CancellationToken::new();
    let options = cookie_agent_coding_runtime::server::ServeOptions {
        acp_agents: vec![cookie_agent_runtime_api::protocol::AcpAgentSettings {
            id: "codex".to_owned(),
            command: vec![
                python_command().to_owned(),
                fixture_script().to_string_lossy().into_owned(),
            ],
            env: BTreeMap::new(),
            description: "Dial-in fixture".to_owned(),
            enabled: true,
        }],
        stop: stop.clone(),
        ..Default::default()
    };
    let served = tokio::spawn(cookie_agent_coding_runtime::server::serve(
        Box::new(runtime),
        options,
    ));
    let settings = crate::runtimes::runtime_settings(&acp.fixture.config, "labpc");
    template
        .connect(
            cookie_agent_runtime_api::RuntimeConnection::new(Box::new(daemon)),
            &settings,
            Some(Arc::clone(&engine.inner.mcp_hub)),
            false,
        )
        .await
        .expect("dial-in runtime connected");
    let id = cookie_agent_protocol::AgentId::new("codex").unwrap();
    let available = |engine: &Engine| {
        engine
            .current_runtime()
            .result
            .snapshot
            .agents
            .iter()
            .find(|agent| agent.id == id)
            .and_then(|agent| agent.runtime.as_ref())
            .map(|runtime| runtime.available)
    };
    with_watchdog("the dial-in agent to register", async {
        while available(engine) != Some(true) {
            engine.refresh_runtime_agents();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    stop.cancel();
    let _ = served.await;
    with_watchdog("the dial-in agent to become unavailable", async {
        while available(engine) != Some(false) {
            engine.refresh_runtime_agents();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    let refused = engine
        .create_session(RunSelection {
            agent: id.clone(),
            model: cookie_agent_protocol::acp_model_selection(&id),
            preset: None,
            acp_runtime: None,
        })
        .expect_err("refused while the runtime is away");
    assert!(refused.to_string().contains("is unavailable"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cron_fire_reaches_an_acp_session_as_its_prompt() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say ready").await;
    let job = engine
        .create_cron(cookie_agent_protocol::CronCreateParams {
            title: Some("Nightly".into()),
            prompt: "echo".into(),
            schedule: cookie_agent_protocol::CronSchedule::In("1h".into()),
            max_runs: None,
            target: cookie_agent_protocol::CronTarget::Root(session),
            mode: None,
            permission_mode: None,
            max_consecutive_failures: None,
            enabled: None,
        })
        .await
        .expect("created");
    let target = job.id.clone();
    let now = jiff::Timestamp::now();
    engine
        .crons_now(move |_, jobs| {
            let job = jobs
                .iter_mut()
                .find(|job| job.id == target)
                .expect("the job");
            job.next_fire = Some(now);
            Ok(())
        })
        .expect("made due");
    engine.cron_tick(jiff::Timestamp::now()).await;
    let run = await_event(engine, session, "the fire's run", |event| {
        matches!(event.payload, EventPayload::RunStarted { .. })
            && event.run_id.is_some()
            && events(engine, session)
                .iter()
                .filter(|event| matches!(event.payload, EventPayload::RunStarted { .. }))
                .count()
                == 2
    })
    .await
    .run_id
    .unwrap();
    let run = events(engine, session)
        .into_iter()
        .rev()
        .find_map(|event| match event.payload {
            EventPayload::RunStarted { .. } => event.run_id,
            _ => None,
        })
        .unwrap_or(run);
    let outcome = finished(engine, session, run).await;
    let echoed = final_text(&outcome);
    assert!(echoed.contains("<scheduled_job cron="), "{echoed}");
    assert!(echoed.contains("echo"), "{echoed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bridge_serves_an_agent_that_connects_while_answering_session_new() {
    let acp = acp_fixture(&[("ACP_FIXTURE_EAGER_MCP", "1")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "eager", "mcp eager").await;
    assert_eq!(final_text(&outcome), "eager: True");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delegation_target_no_runtime_reported_yet_is_a_diagnostic_until_one_does() {
    let document = "---\ndescription: Fixture that delegates\nmode: all\nacp: {}\npermissions:\n  subagent: { fixture: allow, codex: allow, \"cod*\": allow, fxture: allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let diagnostics = engine.configuration_status().diagnostics;
    for name in [
        "`codex`, which is not known yet",
        "`cod*`, which matches no agent yet",
        "`fxture`, which is not known yet",
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains(name)),
            "{name}: {diagnostics:?}"
        );
    }
    let targets = |engine: &Engine| {
        engine
            .current_runtime()
            .result
            .snapshot
            .agents
            .iter()
            .find(|agent| agent.id == agent_id())
            .map(|agent| agent.delegation_targets.clone())
            .unwrap_or_default()
    };
    assert_eq!(targets(engine), [agent_id()]);

    // Delegating to it before its runtime reports it is refused.
    let session = engine.create_session(selection()).unwrap().session_id;
    let call = format!(
        "mcp call delegate_subagent {}",
        serde_json::json!({
            "description": "Child turn",
            "prompt": "say from the child",
            "agent": "codex",
        })
    );
    let outcome = turn(engine, session, "early", &call).await;
    let answer = final_text(&outcome);
    assert!(
        answer.contains("no agent `codex` (no connected runtime offers it)"),
        "{answer}"
    );

    // Once the runtime dials in and reports it, it is a target.
    let template = engine
        .inner
        .runtimes
        .dial_in_template("labpc")
        .expect("dial-in template");
    let (daemon, runtime) = cookie_agent_protocol::in_process_pair(64);
    let stop = tokio_util::sync::CancellationToken::new();
    let served = tokio::spawn(cookie_agent_coding_runtime::server::serve(
        Box::new(runtime),
        cookie_agent_coding_runtime::server::ServeOptions {
            acp_agents: vec![cookie_agent_runtime_api::protocol::AcpAgentSettings {
                id: "codex".to_owned(),
                command: vec![
                    python_command().to_owned(),
                    fixture_script().to_string_lossy().into_owned(),
                ],
                env: BTreeMap::new(),
                description: "Dial-in fixture".to_owned(),
                enabled: true,
            }],
            stop: stop.clone(),
            ..Default::default()
        },
    ));
    let settings = crate::runtimes::runtime_settings(&acp.fixture.config, "labpc");
    template
        .connect(
            cookie_agent_runtime_api::RuntimeConnection::new(Box::new(daemon)),
            &settings,
            Some(Arc::clone(&engine.inner.mcp_hub)),
            false,
        )
        .await
        .expect("dial-in runtime connected");
    let codex = cookie_agent_protocol::AgentId::new("codex").unwrap();
    with_watchdog("the dial-in agent to become a target", async {
        while !targets(engine).contains(&codex) {
            engine.refresh_runtime_agents();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    let diagnostics = engine.configuration_status().diagnostics;
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].contains("`fxture`"), "{diagnostics:?}");
    stop.cancel();
    let _ = served.await;
}

/// The text blocks of each `session/prompt` the agent received.
pub(super) fn prompts(acp: &AcpFixture) -> Vec<Vec<String>> {
    acp.received()
        .iter()
        .filter(|message| message["method"] == "session/prompt")
        .map(|message| {
            message["params"]["prompt"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|block| block["text"].as_str().map(str::to_owned))
                .collect()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_prompt_carries_the_body_the_attachments_the_offered_tools_instructions_and_the_memory()
 {
    // The memory write tools are hidden: part A of the memory section, not
    // its rubric.
    let document = "---\ndescription: Fixture with context\nmode: all\nacp: {}\ntool_groups: { coding: off }\npermissions:\n  memory_write: deny\n---\nYou review changes.\n";
    let acp = acp_fixture(
        &[],
        &[
            ("fixture.md", document),
            ("AGENTS.md", "DO NOT INJECT DAEMON INSTRUCTIONS"),
        ],
    )
    .await;
    write_private_test_file(
        &acp.workspace().join("AGENTS.md"),
        "DO NOT INJECT WORKSPACE INSTRUCTIONS",
    );
    let engine = acp.engine();
    let profile = crate::memory::url::MemoryUrl::parse("user://profile").unwrap();
    let current = engine
        .memory_root()
        .read(&profile)
        .ok()
        .map(|read| read.entry.revision);
    engine
        .memory_root()
        .write(
            &profile,
            &crate::memory::file::MemoryDocument::new(
                "Profile",
                vec!["tea".into()],
                "Ada drinks tea.\n",
            )
            .unwrap()
            .render(),
            crate::memory::store::WriteMode::Client(current.as_ref()),
            |_: &cookie_agent_protocol::AgentId| crate::memory::agents::AgentMemory::Registered,
            &crate::memory::limits::MemoryLimits::all(4096),
            jiff::Timestamp::now(),
        )
        .unwrap();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say one").await;
    turn(engine, session, "second", "say two").await;
    let received = prompts(&acp);
    assert_eq!(received.len(), 2);
    assert!(
        !received
            .iter()
            .flatten()
            .any(|text| text.contains("DO NOT INJECT"))
    );
    assert!(
        engine
            .inner
            .store
            .log(session)
            .unwrap()
            .event_snapshot()
            .iter()
            .all(|event| !matches!(event.payload, EventPayload::AgentMdLoaded { .. }))
    );
    let first = &received[0];
    assert_eq!(first.len(), 7, "{first:#?}");
    // A model run's order: the body, the machines, how to attach files,
    // how to reply silently, the tool instructions, then the memory.
    assert_eq!(first[0], "You review changes.\n");
    // One machine: the routed machines block, its own machine marked, and
    // where the harness's tools run.
    let workspace = cookie_agent_protocol::paths::canonicalize(&acp.workspace()).unwrap();
    let machine = engine
        .runtime_machine("local")
        .expect("the daemon's machine");
    assert!(
        first[1].contains(&format!("<machine name=\"{machine}\"")),
        "{}",
        first[1]
    );
    assert!(first[1].contains("builtin_tools=\"true\""), "{}", first[1]);
    let note = first[1].rsplit("</machines>\n").next().unwrap();
    assert!(note.contains(&format!("`{machine}`")), "{note}");
    assert!(note.contains(&*workspace.to_string_lossy()), "{note}");
    assert_eq!(
        first[2],
        crate::runtime::prompt_blocks::attachments_block(true)
    );
    assert_eq!(first[3], crate::runtime::prompt_blocks::NO_REPLY_PROMPT);
    assert_eq!(
        first[4],
        "<tool_instructions provider=\"builtin.memory\">\nMemory related to this session is included automatically at the start of each session: the user's memory, your own agent memory, the session's project, and the machines its runtimes run on. Use `memory_search` for anything else, such as another project or a machine this session doesn't use.\n</tool_instructions>"
    );
    assert!(
        first[5].starts_with("<system-reminder>\n# Memory\n"),
        "{}",
        first[5]
    );
    assert!(first[5].contains("Ada drinks tea."), "{}", first[5]);
    assert_eq!(first[6], "say one");
    assert_eq!(
        received[1],
        ["say two"],
        "later prompts carry the input only"
    );
    // The session records the context as sent, once, so clients show it.
    let events = events(engine, session);
    let recorded = events
        .iter()
        .filter_map(|event| match &event.payload {
            cookie_agent_protocol::EventPayload::AcpSessionUpdated { update } => update
                .prompt_context
                .clone()
                .map(|context| (context, update.prompt_context_system_prompt)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(recorded, [(first[..6].to_vec(), Some(false))]);
    // The agent reads memory only with its session's context: the second
    // run takes no snapshot of its own.
    let snapshots = events
        .iter()
        .filter(|event| {
            matches!(
                event.payload,
                cookie_agent_protocol::EventPayload::MemoryLoaded { .. }
            )
        })
        .count();
    assert_eq!(snapshots, 1);

    // With the write tools offered, the rubric comes too; with no memory
    // tool offered, no memory section.
    let document = "---\ndescription: Fixture with context\nmode: all\nacp: {}\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say one").await;
    let first = &prompts(&acp)[0];
    assert_eq!(first.len(), 6, "no body: {first:#?}");
    assert!(
        first[0].starts_with("This session is attached to the following machines."),
        "{}",
        first[0]
    );
    assert!(first[1].contains("<attach src="), "{}", first[1]);
    assert_eq!(first[2], crate::runtime::prompt_blocks::NO_REPLY_PROMPT);
    assert!(
        first[3].contains("You manage your own memory."),
        "{}",
        first[3]
    );
    assert!(
        first[4].starts_with("<system-reminder>\n# Memory\n"),
        "{}",
        first[4]
    );
    let document = "---\ndescription: Fixture with context\nmode: all\nacp: {}\ntool_groups: { memory: off }\n---\nBody.\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say one").await;
    let first = &prompts(&acp)[0];
    // Hidden memory tools give no instructions; how to attach files stays.
    assert_eq!(first.len(), 6, "{first:#?}");
    assert_eq!(first[0], "Body.\n");
    assert!(
        first[1].starts_with("This session is attached to the following machines."),
        "{}",
        first[1]
    );
    assert_eq!(
        first[2],
        crate::runtime::prompt_blocks::attachments_block(true)
    );
    assert_eq!(first[3], crate::runtime::prompt_blocks::NO_REPLY_PROMPT);
    assert!(
        first[4].starts_with("<system-reminder>\n# Memory\n"),
        "{}",
        first[4]
    );
    assert_eq!(first[5], "say one");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steer_reaches_the_running_work_as_a_prompt_during_it() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "steer-wait").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    let steered = engine
        .steer(run, "look at notes.txt".into(), origin())
        .await
        .unwrap();
    assert!(steered.accepted);
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "steered: look at notes.txt");
    let record = session_starts(engine, session).pop().unwrap();
    assert!(record.steering);
    let events = events(engine, session);
    let submitted = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::UserInputSubmitted { content, .. }
                if matches!(
                    content.parts().first(),
                    Some(Open::Known(cookie_agent_protocol::UserContentPart::Text { text }))
                        if text == "look at notes.txt"
                ) =>
            {
                Some(event.seq)
            }
            _ => None,
        })
        .expect("the steered input");
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::AcpSessionUpdated { update } if update.steered.as_ref()
            .is_some_and(|steered| steered.user_inputs == [submitted])
    )));
    // The steer is a second `session/prompt`, sent during the work, and
    // the run's one round took it.
    let received = prompts(&acp);
    assert_eq!(received.len(), 2);
    assert_eq!(received[1], ["look at notes.txt"]);
}

/// The texts of the session's committed model turns, in order, and where
/// its steered input stands among them.
fn turn_texts_and_input(engine: &Engine, session: SessionId, input: &str) -> Vec<String> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ModelTurnCommitted { turn, .. } => Some(
                turn.content
                    .iter()
                    .filter_map(|part| match part {
                        cookie_agent_protocol::PersistedAssistantPart::Text { text, .. } => {
                            Some(text.clone())
                        }
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            EventPayload::UserInputSubmitted { content, .. }
                if matches!(
                    content.parts().first(),
                    Some(Open::Known(cookie_agent_protocol::UserContentPart::Text { text }))
                        if text == input
                ) =>
            {
                Some(format!("> {input}"))
            }
            _ => None,
        })
        .filter(|text| !text.is_empty())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steer_the_agent_takes_in_later_stands_after_what_it_said_before() {
    let acp = acp_fixture(&[("ACP_FIXTURE_LATE_STEERS", "1")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "steer-late").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    let steered = engine
        .steer(run, "and banana".into(), origin())
        .await
        .unwrap();
    assert!(steered.accepted);
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "steered: and banana");
    assert_eq!(
        turn_texts_and_input(engine, session, "and banana"),
        ["waiting", "before", "> and banana", "steered: and banana"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn each_message_is_a_paragraph_and_a_thought_starts_at_its_first_word() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "two", "two-messages").await;
    assert_eq!(final_text(&outcome), "first\n\nsecond");
    turn(engine, session, "think", "think-blank done").await;
    let thought = events(engine, session)
        .into_iter()
        .rev()
        .find_map(|event| match event.payload {
            EventPayload::ModelTurnCommitted { turn, .. } => {
                turn.content.into_iter().find_map(|part| match part {
                    cookie_agent_protocol::PersistedAssistantPart::Reasoning { text, .. } => {
                        Some(text)
                    }
                    _ => None,
                })
            }
            _ => None,
        })
        .expect("a thought");
    assert_eq!(thought, "**Pondering**");
}

/// A steer the agent declines stays waiting, as a model run's pending
/// input does: it never reached the transcript, so any client can still
/// take it back. The agent's work outlasts the test's steps (it ends with
/// the cancel), so no timing decides what the test sees.
#[tokio::test(flavor = "multi_thread")]
async fn a_declined_steer_stays_waiting_and_can_be_taken_back() {
    let acp = acp_fixture(&[("ACP_FIXTURE_DECLINE_STEERS", "1")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "steer-wait 30").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    let seq = engine
        .steer(run, "say later".into(), origin())
        .await
        .unwrap()
        .user_input_seq
        .expect("admitted");
    with_watchdog("the agent declined", async {
        while prompts(&acp).len() < 2 || engine.input_is_steering(session, seq) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(!events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::UserInputSubmitted { content, .. }
            if content.as_plain_text() == "say later"
    )));
    assert_eq!(
        engine
            .recall_input(session, seq, EventOrigin::new("client:other").unwrap())
            .await
            .unwrap(),
        cookie_agent_protocol::SessionRecallInputResult::Recalled {
            content: "say later".into()
        }
    );
    engine.cancel_run(run, origin()).await.expect("cancel");
    let outcome = finished(engine, session, run).await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        prompts(&acp).len(),
        2,
        "the declined steer was not sent again, and nothing was left to send"
    );
}

/// A steer the agent declines, left waiting, goes with the agent's next
/// turn, and the session records no steer for it. The agent's work ends
/// once it has declined, so the steer never comes after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_declined_steer_goes_with_the_agents_next_turn() {
    let acp = acp_fixture(&[("ACP_FIXTURE_DECLINE_STEERS", "1")], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "decline-wait").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    engine
        .steer(run, "say later".into(), origin())
        .await
        .unwrap();
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "later");
    // The work's prompt, the declined steer, and the next turn's prompt.
    let received = prompts(&acp);
    assert_eq!(received.len(), 3);
    assert_eq!(received[2], ["say later"]);
    assert!(!events(engine, session).iter().any(|event| matches!(
        &event.payload,
        EventPayload::AcpSessionUpdated { update } if update.steered.is_some()
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_calls_late_input_updates_its_presentation_and_its_content_renders() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "late", "late-input").await;
    assert_eq!(final_text(&outcome), "read");
    let events = events(engine, session);
    let start = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start } => Some(start.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(start.presentation.title.as_str(), "Tool");
    assert!(start.presentation.arguments.is_empty());
    assert_eq!(start.presentation.tool.published_name, "Read");
    // The new presentation is stored with the call's end.
    let presentation = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination }
                if termination.tool_call_id == start.tool_call_id =>
            {
                termination.presentation.clone()
            }
            _ => None,
        })
        .expect("the new presentation");
    assert_eq!(presentation.title.as_str(), "Read notes.txt");
    assert_eq!(
        presentation
            .primary_argument
            .as_ref()
            .map(|text| text.as_str()),
        Some("/work/notes.txt")
    );
    assert_eq!(
        presentation.hint.as_ref().map(|hint| hint.rendered()),
        Some(cookie_agent_protocol::ToolHint::FILE_READ)
    );
    // The path is the header's: nothing else to show.
    assert_eq!(presentation.arguments, []);
    let result = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination } => termination.result.clone(),
            _ => None,
        })
        .unwrap();
    let display = result
        .display
        .iter()
        .filter_map(Open::known)
        .collect::<Vec<_>>();
    assert!(matches!(display[0], DisplayBlock::Markdown { text, .. } if text == "```\none\n```"));
    assert!(matches!(display[1], DisplayBlock::Media { artifact, .. }
        if artifact.media_type == "image/png" && artifact.byte_length == 8));
    assert!(
        matches!(display[2], DisplayBlock::Link { url, label: Some(label) }
        if url == "file:///work/notes.txt" && label == "notes.txt")
    );
    assert_eq!(result.metadata["acp"]["tool_name"], "Read");
}

#[tokio::test(flavor = "multi_thread")]
async fn notices_and_compactions_are_recorded_as_the_agents_own() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "notices", "notices").await;
    let updates = events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::AcpSessionUpdated { update } => Some(update),
            _ => None,
        })
        .collect::<Vec<_>>();
    let notices = updates
        .iter()
        .filter_map(|update| update.notice.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        notices,
        [cookie_agent_protocol::AcpNotice {
            severity: cookie_agent_protocol::AcpNoticeSeverity::Warning,
            title: "Rate limited".into(),
            description: Some("Retrying in 1 s.".into()),
        }]
    );
    // Its start and its end, once each though the agent repeats the end.
    let compactions = updates
        .iter()
        .filter_map(|update| update.compaction.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        compactions,
        [
            cookie_agent_protocol::AcpCompaction {
                compaction_id: "c1".into(),
                state: cookie_agent_protocol::AcpCompactionState::InProgress,
                summary: None,
            },
            cookie_agent_protocol::AcpCompaction {
                compaction_id: "c1".into(),
                state: cookie_agent_protocol::AcpCompactionState::Completed,
                summary: Some("We read notes.txt.".into()),
            },
        ]
    );
    let initialize = acp
        .received()
        .into_iter()
        .find(|message| message["method"] == "initialize")
        .unwrap();
    // Notices and compactions are every v2 client's: nothing to declare.
    assert!(initialize["params"]["capabilities"]["session"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_after_a_steered_one_still_cancels() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "steer-wait").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    engine.steer(run, "go on".into(), origin()).await.unwrap();
    finished(engine, session, run).await;
    wait_for_session_not_running(engine, session).await;
    let run = start(engine, session, "cancel", "wait").await;
    await_event(engine, session, "the agent waiting", |event| {
        event.run_id == Some(run)
            && matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    engine.cancel_run(run, origin()).await.expect("cancel");
    let outcome = finished(engine, session, run).await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    assert!(
        acp.received()
            .iter()
            .any(|message| message["method"] == "session/cancel")
    );
}

/// Dials runtime `runtime_id` in, declaring the scripted agent as `agent`,
/// and waits until the engine registers it. Cancel the token to hang up.
pub(super) async fn dial_in(
    acp: &AcpFixture,
    runtime_id: &str,
    agent: &str,
) -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<String>,
) {
    let engine = acp.engine();
    let template = engine
        .inner
        .runtimes
        .dial_in_template(runtime_id)
        .expect("dial-in template");
    let (daemon, runtime) = cookie_agent_protocol::in_process_pair(64);
    let stop = tokio_util::sync::CancellationToken::new();
    let served = tokio::spawn(cookie_agent_coding_runtime::server::serve(
        Box::new(runtime),
        cookie_agent_coding_runtime::server::ServeOptions {
            acp_agents: vec![cookie_agent_runtime_api::protocol::AcpAgentSettings {
                id: agent.to_owned(),
                command: vec![
                    python_command().to_owned(),
                    fixture_script().to_string_lossy().into_owned(),
                ],
                env: BTreeMap::from([(
                    "ACP_FIXTURE_LOG".to_owned(),
                    acp.log.to_string_lossy().into_owned(),
                )]),
                description: "Dial-in fixture".to_owned(),
                enabled: true,
            }],
            stop: stop.clone(),
            ..Default::default()
        },
    ));
    let settings = crate::runtimes::runtime_settings(&acp.fixture.config, runtime_id);
    template
        .connect(
            cookie_agent_runtime_api::RuntimeConnection::new(Box::new(daemon)),
            &settings,
            Some(Arc::clone(&engine.inner.mcp_hub)),
            false,
        )
        .await
        .expect("dial-in runtime connected");
    let id = cookie_agent_protocol::AgentId::new(agent).unwrap();
    let runtime = cookie_agent_protocol::RuntimeId::new(runtime_id).unwrap();
    with_watchdog("the dial-in agent to register", async {
        while !engine
            .current_runtime()
            .result
            .snapshot
            .agents
            .iter()
            .any(|descriptor| {
                descriptor.id == id
                    && descriptor
                        .runtimes
                        .iter()
                        .any(|offer| offer.runtime_id == runtime && offer.available)
            })
        {
            engine.refresh_runtime_agents();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    (stop, served)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_two_runtimes_offer_runs_on_its_host_its_choice_or_the_first_attached() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let (stop, served) = dial_in(&acp, "labpc", "fixture").await;
    let descriptor = engine
        .current_runtime()
        .result
        .snapshot
        .agents
        .iter()
        .find(|agent| agent.id == agent_id())
        .cloned()
        .unwrap();
    assert_eq!(descriptor.runtime, None, "two runtimes offer it");
    assert_eq!(
        descriptor
            .runtimes
            .iter()
            .map(|offer| offer.runtime_id.as_str())
            .collect::<Vec<_>>(),
        ["labpc", "local"]
    );

    // The default session attaches `local`: it runs there, and
    // `list_agents` says so.
    let session = engine.create_session(selection()).unwrap().session_id;
    let listed = final_text(&turn(engine, session, "list", "mcp call list_agents {}").await);
    // The first offering runtime with a description gives it.
    assert!(
        listed.contains("fixture (all, acp) — Dial-in fixture"),
        "{listed}"
    );
    assert!(
        listed.contains("offered by runtimes: labpc, local"),
        "{listed}"
    );
    assert!(
        listed.contains("runs here: yes, on runtime local"),
        "{listed}"
    );
    assert_eq!(
        session_starts(engine, session)
            .pop()
            .unwrap()
            .runtime_id
            .as_str(),
        "local"
    );
    // `list_runtimes` names the ACP agents each runtime offers.
    let runtimes = engine.list_runtimes_text(session).unwrap();
    for id in ["local", "labpc"] {
        let line = runtimes
            .lines()
            .find(|line| {
                line.trim_start()
                    .starts_with(&format!("<runtime id=\"{id}\""))
            })
            .unwrap_or_else(|| panic!("{id}: {runtimes}"));
        assert!(line.ends_with(" acp_agents=\"fixture\">"), "{line}");
    }

    // A second runtime that offers it can be attached; the agent stays on
    // `local`, where it started.
    let elsewhere = private_tempdir();
    engine
        .attach_runtime(
            session,
            "labpc",
            None,
            Some(elsewhere.path().to_owned()),
            origin(),
        )
        .await
        .expect("a second offering runtime attaches");
    assert_eq!(
        final_text(&turn(engine, session, "stays", "say two").await),
        "two"
    );
    assert_eq!(
        session_starts(engine, session)
            .pop()
            .unwrap()
            .runtime_id
            .as_str(),
        "local"
    );
    // The runtime it started on cannot be detached, and the session cannot
    // choose another for it.
    let local = engine
        .session_runtimes(session)
        .unwrap()
        .into_iter()
        .find(|attachment| attachment.runtime_id.as_str() == "local")
        .unwrap();
    let refused = engine
        .detach_runtime(session, local.name, origin())
        .await
        .expect_err("the host stays");
    assert!(
        refused.to_string().contains("cannot be detached"),
        "{refused}"
    );
    let mut moved = selection();
    moved.acp_runtime = Some(cookie_agent_protocol::RuntimeId::new("labpc").unwrap());
    assert!(
        engine
            .select_model(session, moved.clone(), origin())
            .await
            .is_err()
    );
    // Another runtime that offers it detaches freely.
    let labpc = engine
        .session_runtimes(session)
        .unwrap()
        .into_iter()
        .find(|attachment| attachment.runtime_id.as_str() == "labpc")
        .unwrap();
    engine
        .detach_runtime(session, labpc.name, origin())
        .await
        .expect("a runtime that does not run it detaches");

    // With none of them attached and none chosen, it cannot run.
    let none = engine
        .create_session_with_permissions(
            selection(),
            None,
            Vec::new(),
            crate::SessionRuntimes {
                runtimes: Some(Vec::new()),
                global: true,
                cwd: None,
            },
        )
        .await
        .expect_err("no offering runtime attached");
    assert!(
        none.to_string()
            .contains("`fixture` needs a runtime that offers it attached: labpc, local"),
        "{none}"
    );
    // Chosen, the runtime is attached for it, and it runs there.
    let chosen = engine
        .create_session_with_permissions(
            moved.clone(),
            None,
            Vec::new(),
            crate::SessionRuntimes {
                runtimes: Some(Vec::new()),
                global: true,
                cwd: None,
            },
        )
        .await
        .expect("the chosen runtime is attached")
        .session_id;
    assert!(
        engine
            .session_runtimes(chosen)
            .unwrap()
            .iter()
            .any(|attachment| attachment.runtime_id.as_str() == "labpc")
    );
    final_text(&turn(engine, chosen, "chosen", "say three").await);
    assert_eq!(
        session_starts(engine, chosen)
            .pop()
            .unwrap()
            .runtime_id
            .as_str(),
        "labpc"
    );
    // With both attached, the first runs it, unless one is chosen.
    let both = |selection: RunSelection| crate::SessionRuntimes {
        runtimes: Some(vec![
            crate::SessionRuntimeRequest {
                runtime_id: "local".to_owned(),
                capability: Some("coding".to_owned()),
                workspace: Some(acp.workspace()),
            },
            crate::SessionRuntimeRequest {
                runtime_id: "labpc".to_owned(),
                capability: None,
                workspace: Some(elsewhere.path().to_owned()),
            },
        ]),
        global: true,
        cwd: {
            let _ = selection;
            None
        },
    };
    for (pick, expected) in [(selection(), "local"), (moved, "labpc")] {
        let session = engine
            .create_session_with_permissions(pick.clone(), None, Vec::new(), both(pick))
            .await
            .expect("two offering runtimes attach")
            .session_id;
        final_text(&turn(engine, session, "both", "say four").await);
        assert_eq!(
            session_starts(engine, session)
                .pop()
                .unwrap()
                .runtime_id
                .as_str(),
            expected
        );
    }
    stop.cancel();
    let _ = served.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_document_without_an_acp_block_shadows_a_declaration() {
    let document = "---\ndescription: The daemon's own fixture\nmode: primary\nmodels: [{ model: \"custom.test/a-model\" }]\n---\nHello.\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let descriptor = engine
        .current_runtime()
        .result
        .snapshot
        .agents
        .iter()
        .find(|agent| agent.id == agent_id())
        .cloned()
        .expect("the daemon agent");
    assert_eq!(descriptor.description, "The daemon's own fixture");
    assert!(descriptor.runtimes.is_empty());
    assert_eq!(
        engine.configuration_status().diagnostics,
        [
            "ACP agent `fixture` of runtime `local` is ignored: the agent document `fixture` has \
          no `acp` block, so `fixture` is a daemon agent; give the document an `acp: {}` block \
          to make it the ACP agent's"
        ]
    );
}

/// Whether process `pid` is still running (a zombie is not).
#[cfg(unix)]
fn running(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(") ")
            .is_none_or(|(_, rest)| !rest.starts_with('Z')),
        Err(_) if Path::new("/proc/self/stat").exists() => false,
        Err(_) => std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success()),
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_engine_shutdown_leaves_no_agent_process_behind() {
    let markers = private_tempdir();
    let agent = markers.path().join("agent.pid");
    let child = markers.path().join("child.pid");
    let acp = acp_fixture(
        &[
            ("ACP_FIXTURE_PID_FILE", &agent.to_string_lossy()),
            ("ACP_FIXTURE_CHILD_PID_FILE", &child.to_string_lossy()),
        ],
        &[],
    )
    .await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    assert_eq!(
        final_text(&turn(engine, session, "hi", "say hi").await),
        "hi"
    );
    let pids = [agent, child].map(|file| std::fs::read_to_string(file).expect("a pid"));
    for pid in &pids {
        assert!(running(pid), "process {pid} runs before the shutdown");
    }
    // The daemon's SIGTERM, its shutdown, and `daemon.restart` all end here.
    engine.shutdown().await;
    // The agent is reaped before the shutdown returns; its child, killed
    // with its process group, is gone a moment later.
    assert!(!running(&pids[0]), "the agent outlived the shutdown");
    with_watchdog("the agent's processes to be gone", async {
        while pids.iter().any(|pid| running(pid)) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_while_a_steer_is_being_taken_still_cancels_the_agents_turn() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "wait", "steer-wait").await;
    await_event(engine, session, "the agent waiting", |event| {
        matches!(&event.payload, EventPayload::ModelAttemptStarted { .. })
    })
    .await;
    // The steer wakes the round, which stops while it takes the input; the
    // run is cancelled meanwhile.
    let (reached, release) = engine.install_prompt_before_claim_hook_for_test();
    engine.steer(run, "go on".into(), origin()).await.unwrap();
    with_watchdog("the round taking the steer", async {
        reached.await.expect("the round reached the claim");
    })
    .await;
    engine.cancel_run(run, origin()).await.expect("cancel");
    release.notify_one();
    let outcome = finished(engine, session, run).await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    let received = acp.received();
    assert!(
        received
            .iter()
            .any(|message| message["method"] == "session/cancel"),
        "the cancel reached the agent"
    );
    assert!(
        !received
            .iter()
            .any(|message| message["method"] == "_session/steering"),
        "no steer went out once the run was cancelled"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commands_terminal_output_streams_into_the_call_and_is_retained() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let live = record_live_messages(engine, session).await;
    let outcome = turn(engine, session, "terminal", "terminal").await;
    assert_eq!(final_text(&outcome), "ran");
    let events = events(engine, session);
    let call_of = |title: &str| {
        events
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ToolCallStarted { start }
                    if start.presentation.title.as_str() == title =>
                {
                    Some(start.tool_call_id)
                }
                _ => None,
            })
            .unwrap()
    };
    let termination_of = |call| {
        events
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ToolCallTerminated { termination }
                    if termination.tool_call_id == call =>
                {
                    Some(termination.clone())
                }
                _ => None,
            })
            .unwrap()
    };
    let terminal = |result: &cookie_agent_protocol::PersistedToolResult| {
        result
            .display
            .iter()
            .find_map(|block| match block {
                Open::Known(DisplayBlock::Terminal {
                    segments,
                    exit_code,
                    ..
                }) => Some((
                    segments
                        .iter()
                        .map(|segment| segment.text.as_str())
                        .collect::<String>(),
                    *exit_code,
                )),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a terminal block: {result:?}"))
    };

    // Codex's way: chunks, then a failing exit.
    // Commands show as cookie's own `bash` calls do.
    let codex = call_of("Run `make test`");
    let failed = termination_of(codex);
    assert_eq!(failed.outcome, ToolTerminationOutcome::Failed);
    assert_eq!(
        failed.error.as_ref().unwrap().message.as_str(),
        "the command exited with code 3"
    );
    let partial = failed.result.expect("the output it printed");
    assert_eq!(
        terminal(&partial),
        (
            "building\n\u{1b}[31mFAILED\u{1b}[0m 1 test\n".to_owned(),
            Some(3)
        )
    );
    assert_eq!(
        partial.output,
        "building\n\u{1b}[31mFAILED\u{1b}[0m 1 test\n"
    );
    let retained = partial.retained_output.expect("the retained output");
    assert_eq!(retained.streams[0].byte_length, partial.output.len() as u64);
    assert!(!retained.streams[0].truncated);
    // The first chunk replaced the live display with the terminal; the
    // next one appended to it.
    let messages = live.lock().unwrap().clone();
    let progress = messages
        .iter()
        .filter_map(|message| match message {
            cookie_agent_protocol::EventSubscriptionMessage::Transient { event } => {
                match &event.payload {
                    EventPayload::ToolCallProgress {
                        tool_call_id,
                        display: Some(Open::Known(delta)),
                        ..
                    } if *tool_call_id == codex => Some(delta.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(progress.iter().any(|delta| matches!(
        delta,
        cookie_agent_protocol::DisplayDelta::Replace { blocks }
            if matches!(blocks.first(), Some(Open::Known(DisplayBlock::Terminal { segments, .. }))
                if segments.len() == 1 && segments[0].text == "building\n")
    )));
    assert!(progress.iter().any(|delta| matches!(
        delta,
        cookie_agent_protocol::DisplayDelta::Append { index: 0, text, stream: Some(_) }
            if text == "\u{1b}[31mFAILED\u{1b}[0m 1 test\n"
    )));

    // Claude Code's way: the whole output once, its terminal replacing the
    // description, then the exit.
    let claude = termination_of(call_of("Run `ls`"));
    assert_eq!(claude.outcome, ToolTerminationOutcome::Completed);
    let result = claude.result.unwrap();
    assert_eq!(terminal(&result), ("notes.txt\n".to_owned(), Some(0)));
    assert_eq!(result.display.len(), 1, "{:?}", result.display);
    assert_eq!(result.output, "notes.txt\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_boolean_option_is_a_toggle_set_with_a_boolean() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "first", "say hello").await;
    let initialize = acp
        .received()
        .into_iter()
        .find(|message| message["method"] == "initialize")
        .unwrap();
    // A v2 client takes boolean options without saying so.
    assert_eq!(initialize["params"]["protocolVersion"], 2);
    let fast = |options: &[cookie_agent_protocol::AcpConfigOption]| {
        options
            .iter()
            .find(|option| option.id == "fast")
            .cloned()
            .expect("the boolean option")
    };
    let recorded = events(engine, session)
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::AcpSessionUpdated { update } => update.options.clone(),
            _ => None,
        })
        .unwrap();
    let option = fast(&recorded);
    assert_eq!(
        option.kind,
        cookie_agent_protocol::AcpConfigOptionKind::Boolean
    );
    assert_eq!(option.current_value, "false");
    assert_eq!(
        option
            .values
            .iter()
            .map(|value| (value.value.as_str(), value.name.as_str()))
            .collect::<Vec<_>>(),
        [("true", "On"), ("false", "Off")]
    );
    let set = |value: &str| {
        engine.set_session_agent_option(cookie_agent_protocol::SessionAgentOptionSetParams {
            session,
            option_id: "fast".to_owned(),
            value: value.to_owned(),
        })
    };
    let result = set("true").await.expect("the toggle set");
    assert_eq!(fast(&result.options).current_value, "true");
    let request = acp
        .received()
        .into_iter()
        .rfind(|message| message["method"] == "session/set_config_option")
        .unwrap();
    assert_eq!(request["params"]["type"], "boolean");
    assert_eq!(request["params"]["value"], true);
    let refused = set("on").await.expect_err("not a boolean's value");
    assert!(refused.to_string().contains("no value `on`"), "{refused}");
}

/// A wake to steer with nothing to steer, such as the one each round
/// starts with, taken between two chunks of one message of the agent's,
/// leaves the message one turn: text, image, and text.
#[tokio::test(flavor = "multi_thread")]
async fn a_wake_with_nothing_to_steer_does_not_split_the_agents_message() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let markers = tempfile::tempdir().unwrap();
    let go = markers.path().join("go");
    let run = start(
        engine,
        session,
        "picture",
        &format!("picture-after {}", go.display()),
    )
    .await;
    await_event(engine, session, "the text before the image", |event| {
        matches!(
            event.payload,
            EventPayload::ModelOutputStarted {
                kind: cookie_agent_protocol::StreamedOutputKind::Text,
                ..
            }
        )
    })
    .await;
    // Its runner holds the text and waits on the agent: the wake comes now.
    let wakes = &engine.inner.test_hooks.acp_steer_wakes;
    let before = wakes.load(std::sync::atomic::Ordering::Acquire);
    engine.inner.acp.processes.steering_input(session);
    crate::eventually::eventually(std::time::Duration::from_secs(30), "the wake taken", || {
        wakes.load(std::sync::atomic::Ordering::Acquire) > before
    })
    .await;
    std::fs::write(&go, "").unwrap();
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "Here it is:A picture.");
    let turns = events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ModelTurnCommitted { turn, .. } => Some(turn.content),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        matches!(
            turns.iter().map(Vec::as_slice).collect::<Vec<_>>()[..],
            [[
                PersistedAssistantPart::Text { .. },
                PersistedAssistantPart::File { .. },
                PersistedAssistantPart::Text { .. },
            ]]
        ),
        "{turns:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_image_in_the_agents_message_is_media_of_its_turn() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let outcome = turn(engine, session, "picture", "picture").await;
    assert_eq!(final_text(&outcome), "Here it is:A picture.");
    let content = events(engine, session)
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::ModelTurnCommitted { turn, .. } => Some(turn.content),
            _ => None,
        })
        .unwrap();
    let [
        PersistedAssistantPart::Text { text: before, .. },
        PersistedAssistantPart::File { file },
        PersistedAssistantPart::Text { text: after, .. },
    ] = &content[..]
    else {
        panic!("text, an image, and text: {content:?}");
    };
    assert_eq!(
        (before.as_str(), after.as_str()),
        ("Here it is:", "A picture.")
    );
    assert_eq!(file.media_type.as_str(), "image/png");
    let cookie_agent_protocol::PersistedFileSource::Artifact {
        byte_length,
        sha256,
        ..
    } = &file.source
    else {
        panic!("an artifact: {file:?}");
    };
    assert_eq!(*byte_length, 8);
    // The artifact holds the image's bytes.
    let bytes = engine
        .inner
        .artifacts
        .read_verified_attachment(
            session,
            &cookie_agent_protocol::ToolAttachment {
                mime_type: file.media_type.clone(),
                filename: None,
                byte_length: *byte_length,
                sha256: sha256.clone(),
                reference: cookie_agent_protocol::ArtifactReference {
                    uri: format!("artifact://sha256/{}", sha256.as_str()),
                },
            },
        )
        .expect("the image");
    assert_eq!(&bytes[..], b"\x89PNG\r\n\x1a\n");
}

/// The question `elicitation_requested` of `session` records next after
/// `after` such questions.
async fn question(
    engine: &Engine,
    session: SessionId,
    after: usize,
) -> cookie_agent_protocol::ElicitationRequest {
    await_event(engine, session, "a question", |event| {
        matches!(event.payload, EventPayload::ElicitationRequested { .. })
            && questions(engine, session).len() > after
    })
    .await;
    questions(engine, session).remove(after)
}

fn questions(
    engine: &Engine,
    session: SessionId,
) -> Vec<cookie_agent_protocol::ElicitationRequest> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ElicitationRequested { request } => Some(request),
            _ => None,
        })
        .collect()
}

fn resolutions(
    engine: &Engine,
    session: SessionId,
) -> Vec<cookie_agent_protocol::ElicitationResolution> {
    events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ElicitationResolved { resolution } => Some(resolution),
            _ => None,
        })
        .collect()
}

fn respond(
    session: SessionId,
    question: &cookie_agent_protocol::ElicitationRequest,
    action: cookie_agent_protocol::ElicitationAction,
    content: Option<serde_json::Value>,
) -> cookie_agent_protocol::ElicitationRespondParams {
    cookie_agent_protocol::ElicitationRespondParams {
        session,
        elicitation_id: question.elicitation_id,
        action,
        content: content.map(|content| serde_json::from_value(content).expect("content")),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_form_question_waits_for_the_users_answer() {
    use cookie_agent_protocol::{ElicitationAction, ElicitationAnsweredBy, ElicitationInput};

    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "ask", "elicit form").await;
    let asked = question(engine, session, 0).await;
    assert_eq!(asked.agent.as_str(), "fixture");
    assert_eq!(asked.message, "How should I go?");
    assert!(asked.url.is_none());
    // The question belongs to the call the agent announced it with.
    let call = events(engine, session)
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::ToolCallStarted { start } => Some(start.tool_call_id),
            _ => None,
        });
    assert_eq!(asked.tool_call_id, call);
    let form = asked.form.clone().expect("a form");
    let fields = form
        .fields
        .iter()
        .map(|field| (field.name.as_str(), field.required))
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            ("count", false),
            ("ok", false),
            ("question_0", true),
            ("question_0_custom", false),
            ("tags", false),
        ]
    );
    assert!(matches!(
        form.fields[2].input.known(),
        Some(ElicitationInput::Choice { choices, .. }) if choices.len() == 2
    ));

    // An answer that leaves out the required field is refused, and the
    // question still waits.
    let refused = engine
        .respond_elicitation(respond(
            session,
            &asked,
            ElicitationAction::Accept,
            Some(serde_json::json!({"count": 3})),
        ))
        .await
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "the answer does not fit the form: Plan is required"
    );
    engine
        .respond_elicitation(respond(
            session,
            &asked,
            ElicitationAction::Accept,
            Some(serde_json::json!({"question_0": "fast", "tags": ["y"], "count": 3, "ok": true})),
        ))
        .await
        .expect("answered");
    let outcome = finished(engine, session, run).await;
    assert_eq!(
        final_text(&outcome),
        r#"elicitation: accept {"count":3,"ok":true,"question_0":"fast","tags":["y"]}"#
    );
    let resolved = resolutions(engine, session);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].elicitation_id, asked.elicitation_id);
    assert_eq!(resolved[0].action, ElicitationAction::Accept);
    assert_eq!(resolved[0].answered_by, ElicitationAnsweredBy::User);
    assert_eq!(resolved[0].content.len(), 4);
    // A second answer finds nothing waiting.
    let again = engine
        .respond_elicitation(respond(session, &asked, ElicitationAction::Decline, None))
        .await
        .unwrap_err();
    assert!(
        matches!(again, crate::EngineError::ElicitationNotPending(id) if id == asked.elicitation_id)
    );
    // `initialize` declared both modes.
    let initialize = acp
        .received()
        .into_iter()
        .find(|message| message["method"] == "initialize")
        .expect("initialize");
    assert_eq!(
        initialize["params"]["capabilities"]["elicitation"],
        serde_json::json!({"form": {}, "url": {}})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_url_question_and_one_the_agent_completes() {
    use cookie_agent_protocol::{ElicitationAction, ElicitationAnsweredBy};

    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "url", "elicit url").await;
    let asked = question(engine, session, 0).await;
    assert_eq!(asked.message, "Sign in to Example.");
    assert_eq!(
        asked.url.as_deref(),
        Some("https://example.com/connect?id=url-1")
    );
    assert!(asked.form.is_none());
    engine
        .respond_elicitation(respond(session, &asked, ElicitationAction::Decline, None))
        .await
        .expect("declined");
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "elicitation: decline null");
    wait_for_session_not_running(engine, session).await;

    // The agent reports the page's interaction finished (after an unknown
    // ID, which is ignored) before the user answers: that accepts it.
    let run = start(engine, session, "complete", "elicit url-complete").await;
    question(engine, session, 1).await;
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "elicitation: accept null");
    let resolved = resolutions(engine, session);
    assert_eq!(
        resolved
            .iter()
            .map(|resolution| (resolution.action, resolution.answered_by))
            .collect::<Vec<_>>(),
        [
            (ElicitationAction::Decline, ElicitationAnsweredBy::User),
            (ElicitationAction::Accept, ElicitationAnsweredBy::Completed),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_answers_a_waiting_question_cancel() {
    use cookie_agent_protocol::{ElicitationAction, ElicitationAnsweredBy};

    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let run = start(engine, session, "ask", "elicit-wait form").await;
    let asked = question(engine, session, 0).await;
    engine.cancel_run(run, origin()).await.expect("cancel");
    let outcome = finished(engine, session, run).await;
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    assert!(
        acp.received()
            .iter()
            .any(|message| message["outcome"] == "cancel null")
    );
    let resolved = resolutions(engine, session);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].elicitation_id, asked.elicitation_id);
    assert_eq!(resolved[0].action, ElicitationAction::Cancel);
    assert_eq!(resolved[0].answered_by, ElicitationAnsweredBy::RunEnded);
    assert_eq!(resolved[0].reason.as_deref(), Some("the run was cancelled"));
    // The question was resolved before the run finished.
    let kinds = events(engine, session)
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ElicitationResolved { .. } => Some("resolved"),
            EventPayload::RunFinished { .. } => Some("finished"),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(kinds, ["resolved", "finished"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unattended_session_declines_a_question_at_once() {
    use cookie_agent_protocol::{ElicitationAction, ElicitationAnsweredBy, PermissionMode};

    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    engine
        .set_permission_mode(session, PermissionMode::AutoApproveN, origin())
        .await
        .expect("mode");
    let outcome = turn(engine, session, "ask", "elicit form").await;
    assert_eq!(final_text(&outcome), "elicitation: decline null");
    assert_eq!(questions(engine, session).len(), 1);
    let resolved = resolutions(engine, session);
    assert_eq!(resolved[0].action, ElicitationAction::Decline);
    assert_eq!(resolved[0].answered_by, ElicitationAnsweredBy::Unattended);
    assert!(
        resolved[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("auto_approve_n")),
        "{:?}",
        resolved[0].reason
    );

    // A headless driver declines what waits in a tree it runs.
    engine
        .set_permission_mode(session, PermissionMode::Ask, origin())
        .await
        .expect("mode");
    let run = start(engine, session, "headless", "elicit url").await;
    question(engine, session, 1).await;
    assert_eq!(
        engine.decline_unattended_questions(session, "a headless run has no one to answer"),
        1
    );
    let outcome = finished(engine, session, run).await;
    assert_eq!(final_text(&outcome), "elicitation: decline null");
    let resolved = resolutions(engine, session);
    assert_eq!(resolved[1].answered_by, ElicitationAnsweredBy::Unattended);
    assert_eq!(
        resolved[1].reason.as_deref(),
        Some("a headless run has no one to answer")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agents_input_counts_its_cache_and_its_rounds_cost_is_the_sessions() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(engine, session, "cached", "cached").await;
    let usage = events(engine, session)
        .into_iter()
        .rev()
        .find_map(|event| match event.payload {
            EventPayload::ModelUsageRecorded { usage, .. } => Some(usage),
            _ => None,
        })
        .expect("the round's usage");
    assert_eq!(
        usage.input_tokens,
        Some(125),
        "uncached, cache reads and writes"
    );
    assert_eq!(usage.input_tokens_no_cache, Some(20));
    assert_eq!(usage.input_tokens_cache_read, Some(100));
    assert_eq!(usage.input_tokens_cache_write, Some(5));
    // A round of several steps (a thought, text, a tool call) reports its
    // usage and cost once: the session's cost is the round's.
    let priced = engine.create_session(selection()).unwrap().session_id;
    turn(engine, priced, "work", "work").await;
    let usage = engine.session_usage(priced).expect("usage").usage;
    assert_eq!(usage.request_count, 1, "{usage:?}");
    assert_eq!(usage.estimated_cost_usd, Some(0.5), "{usage:?}");
}

/// An ACP agent's reply attaches files as a model's does, from the agent's
/// own machine, and hears of a failed one with its next prompt.
#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agents_reply_attaches_files_and_hears_of_failures() {
    let acp = acp_fixture(&[], &[]).await;
    let engine = acp.engine();
    std::fs::write(acp.workspace().join("note.txt"), "a note").unwrap();
    let session = engine.create_session(selection()).unwrap().session_id;
    turn(
        engine,
        session,
        "first",
        "say <attach src=\"note.txt\"/> <attach src=\"gone.txt\"/>",
    )
    .await;
    let mut outcomes = Vec::new();
    for _ in 0..200 {
        outcomes = engine
            .inner
            .store
            .log(session)
            .unwrap()
            .event_snapshot()
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::AssistantAttachment {
                    ordinal, outcome, ..
                } => Some((*ordinal, outcome.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        if outcomes.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert!(
        matches!(&outcomes[0], (0, cookie_agent_protocol::AttachmentOutcome::Attached { file }) if file.filename.as_deref() == Some("note.txt")),
        "{outcomes:?}"
    );
    assert!(
        matches!(
            &outcomes[1],
            (1, cookie_agent_protocol::AttachmentOutcome::Failed { .. })
        ),
        "{outcomes:?}"
    );
    turn(engine, session, "second", "say ok").await;
    let second = &prompts(&acp)[1];
    assert!(
        second
            .iter()
            .any(|part| part.starts_with("<system-reminder>\nAttachments of your last reply that were not attached:\n- gone.txt: ")),
        "{second:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scoped_agent_md_does_not_hold_a_coding_write_over_the_acp_bridge() {
    let document = "---\ndescription: Fixture writer\nmode: all\nacp: {}\npermissions: { read: allow, write: allow }\n---\n";
    let acp = acp_fixture(&[], &[("fixture.md", document)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    let src = acp.workspace().join("src");
    create_private_test_dir(&src);
    std::fs::write(src.join("AGENTS.md"), "not the harness's instructions").unwrap();
    let target = src.join("written.txt");
    let outcome = turn(
        engine,
        session,
        "write",
        &format!(
            "mcp call write {}",
            serde_json::json!({"path": target, "content": "bridge wrote"})
        ),
    )
    .await;
    assert!(
        final_text(&outcome).ends_with("error: False"),
        "{}",
        final_text(&outcome)
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), "bridge wrote");
    assert!(
        engine
            .inner
            .store
            .log(session)
            .unwrap()
            .events()
            .iter()
            .all(|event| !matches!(event.payload, EventPayload::ScopedAgentMdLoaded { .. }))
    );
    engine.shutdown().await;
}
