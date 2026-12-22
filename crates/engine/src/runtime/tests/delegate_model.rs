//! `delegate_subagent`'s `model` and `effort`
//! (`docs/site/specs/delegate-model-effort.md` sections 3 to 7): the chain a
//! child freezes, the level each of its models runs at, and what the result
//! says it started on.

use std::sync::Arc;

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventOrigin, ModelSelection, RunSelection, RunStartParams, SessionId,
};

use super::support::*;
use crate::runtime::delegation::model_choice::{apply_effort, level_names, native_chain};

/// `a-model` has the variants `zeta`, `alpha`, `precise` (three levels, in
/// that order) and `z-model` none; `c-model` has four levels.
const C_MODEL: &str = "\n[providers.\"custom.test\".models.\"c-model\"]\ndisplay_name = \"C Model\"\ncapabilities = { input = [\"text\"], output = [\"text\"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = true, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = true, native_replay = \"unsupported\", media = {} }\nvariants = { low = { }, medium = { }, high = { }, max = { } }\ndefault_variant = \"medium\"\n";

/// Titles come from a model request of their own; the scripts count requests.
const NO_TITLES: &str = "\n[session_title]\ngenerate_on_first_turn = false\n";

pub(super) const A: &str = "custom.test/a-model";
pub(super) const C: &str = "custom.test/c-model";
pub(super) const Z: &str = "custom.test/z-model";

const PRIMARY: &str = "---\ndescription: Lead\nmode: primary\nmodels:\n  - custom.test/a-model\n  - custom.test/z-model\npermissions:\n  subagent:\n    worker: allow\n    plain: allow\n---\nLead.\n";
/// Models of its own: a, then c.
const WORKER: &str = "---\ndescription: Worker\nmode: subagent\nmodels:\n  - custom.test/a-model\n  - custom.test/c-model\npermissions: {}\n---\nWork.\n";
/// No models of its own: it runs its parent's.
const PLAIN: &str =
    "---\ndescription: Plain\nmode: subagent\nmodels: []\npermissions: {}\n---\nWork.\n";

pub(super) async fn fixture(endpoint: &str) -> Fixture {
    let fixture = synthetic_default_fixture_with_config(
        Some(PRIMARY),
        endpoint,
        &format!("{C_MODEL}{NO_TITLES}"),
    )
    .expect("engine");
    let agents = fixture._directory.path().join(".cookie-agent/agents");
    write_private_test_file(&agents.join("worker.md"), WORKER);
    write_private_test_file(&agents.join("plain.md"), PLAIN);
    fixture
        .engine
        .reload_configuration()
        .await
        .expect("reloaded configuration");
    fixture
}

pub(super) fn selection(model: &str) -> RunSelection {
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

pub(super) async fn set_field(fixture: &Fixture, key: &str, value: serde_json::Value) {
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
                key: vec![key.to_owned()],
                value,
            }],
        )
        .await
        .expect("applied change");
}

/// `model@variant` of each model of `chain`, `model` alone without one.
fn show(chain: &[ModelSelection]) -> Vec<String> {
    chain
        .iter()
        .map(|selection| match &selection.variant {
            Some(variant) => format!("{}@{variant}", selection.model),
            None => selection.model.to_string(),
        })
        .collect()
}

fn base(models: &[&str]) -> Vec<ModelSelection> {
    models
        .iter()
        .map(|model| ModelSelection {
            model: model.parse().expect("model"),
            variant: None,
        })
        .collect()
}

async fn resolve(
    fixture: &Fixture,
    chain: &[&str],
    model: Option<&str>,
) -> Result<Vec<String>, String> {
    let runtime = fixture.engine.current_runtime();
    let config = fixture.engine.inner.config.load();
    native_chain(
        &runtime,
        crate::runtime_snapshot::ModelVariables::of(&config.runtime),
        base(chain),
        model,
    )
    .map(|chain| show(&chain))
}

#[tokio::test]
async fn a_model_key_moves_to_the_front_or_runs_before_the_chain() {
    let fixture = fixture("http://127.0.0.1:9/v1").await;
    assert_eq!(resolve(&fixture, &[A, C], None).await.unwrap(), [A, C]);
    // A key of the chain moves to the front, the others keep their order.
    assert_eq!(
        resolve(&fixture, &[A, C, Z], Some(C)).await.unwrap(),
        [C, A, Z]
    );
    assert_eq!(
        resolve(&fixture, &[A, C, Z], Some(Z)).await.unwrap(),
        [Z, A, C]
    );
    // A key outside it runs first, then the whole chain.
    assert_eq!(
        resolve(&fixture, &[A, C], Some(Z)).await.unwrap(),
        // `z-model` has no variants; `a-model` and `c-model` come as given.
        [Z, A, C]
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_name_puts_its_fields_list_in_front_and_an_unset_one_is_refused() {
    let fixture = fixture("http://127.0.0.1:9/v1").await;
    let error = resolve(&fixture, &[A, C], Some("small_model"))
        .await
        .expect_err("unset field");
    assert!(error.contains("`small_model` is not set"), "{error}");
    set_field(&fixture, "small_model", serde_json::json!([C, Z])).await;
    set_field(&fixture, "utility_model", serde_json::json!(A)).await;
    // The field's list, then the chain without the models already in it.
    let chain = resolve(&fixture, &[A, C], Some("small_model"))
        .await
        .unwrap();
    assert_eq!(chain.len(), 3);
    assert!(chain[0].starts_with(C) && chain[1].starts_with(Z) && chain[2].starts_with(A));
    let chain = resolve(&fixture, &[A, C], Some("utility_model"))
        .await
        .unwrap();
    assert_eq!(chain.len(), 2);
    assert!(chain[0].starts_with(A) && chain[1].starts_with(C));
    let error = resolve(&fixture, &[A, C], Some("default_model"))
        .await
        .map(|_| ())
        .err();
    // `default_model` is a name too: set in this fixture or refused by name.
    assert!(error.is_none_or(|error| error.contains("`default_model`")));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn an_unknown_model_is_refused_with_the_closest_ones_and_the_names() {
    let fixture = fixture("http://127.0.0.1:9/v1").await;
    for written in ["custom.test/c", "other.test/c-model", "c-model"] {
        let error = resolve(&fixture, &[A], Some(written))
            .await
            .expect_err("unknown model");
        assert!(error.contains(&format!("`{written}` is not a connected model")));
        assert!(error.contains("`default_model`, `small_model`, or `utility_model`"));
        assert!(error.contains("`list_agents` lists every model"));
        assert!(error.contains("Closest:") && error.contains(C), "{error}");
    }
    let error = resolve(&fixture, &[A], Some("nothing.at/all"))
        .await
        .expect_err("unknown");
    assert!(!error.contains("Closest"), "{error}");
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn effort_maps_over_each_models_own_levels() {
    let fixture = fixture("http://127.0.0.1:9/v1").await;
    let runtime = fixture.engine.current_runtime();
    let key = |model: &str| model.parse::<cookie_agent_protocol::ModelKey>().unwrap();
    // The levels, least thinking first, as the effort control lists them.
    let levels_a = level_names(&runtime, &key(A));
    let levels_c = level_names(&runtime, &key(C));
    assert_eq!((levels_a.len(), levels_c.len()), (3, 4));
    assert!(level_names(&runtime, &key(Z)).is_empty());
    let mapped = |effort: i64| {
        let mut chain = base(&[A, C, Z]);
        apply_effort(&runtime, &mut chain, effort);
        show(&chain)
    };
    let expect = |a: usize, c: usize| {
        [
            format!("{A}@{}", levels_a[a]),
            format!("{C}@{}", levels_c[c]),
            Z.to_owned(),
        ]
    };
    // Negative, and a model with no levels: nothing changes.
    for effort in [-1, -50] {
        assert_eq!(mapped(effort), [A, C, Z]);
    }
    assert_eq!(mapped(0), expect(0, 0));
    assert_eq!(mapped(100), expect(2, 3));
    // 25 of three levels is the tie 0.5, which goes to the lower level.
    assert_eq!(mapped(25), expect(0, 1));
    assert_eq!(mapped(26), expect(1, 1));
    assert_eq!(mapped(75), expect(1, 2));
    fixture.engine.shutdown().await;
}

/// Runs one scripted delegation of `arguments` to `agent` from a parent on
/// `a-model` and returns the child's frozen chain and the text the parent
/// read back.
async fn delegate(
    configure: impl AsyncFnOnce(&Fixture),
    agent: &str,
    arguments: serde_json::Value,
) -> (Vec<String>, String, String) {
    let (endpoint, responses, captured) = scripted_channel_server(3).await;
    let mut call = serde_json::json!({
        "agent": agent,
        "description": "Scripted child",
        "prompt": "scripted child task",
    });
    call.as_object_mut()
        .unwrap()
        .extend(arguments.as_object().unwrap().clone());
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "delegate this task",
            scripted_tool_body("delegate-call", "delegate_subagent", call),
        ))
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "scripted child task",
            scripted_text_body("child report"),
        ))
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("parent done"),
        ))
        .unwrap();
    let fixture = fixture(&endpoint).await;
    configure(&fixture).await;
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection(A))
        .unwrap()
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent,
                client_run_id: ClientRunId::new("delegate-model").unwrap(),
                selection: selection(A),
                content: "delegate this task".into(),
            },
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    wait_for_session_not_running(&fixture.engine, parent).await;
    let requests = with_watchdog("captured requests", captured).await.unwrap();
    let read_back = request_body(requests.last().expect("a request")).to_string();
    let children = fixture.engine.children(parent).expect("children");
    let chain = children
        .first()
        .map(|child| frozen_chain(&fixture, child.session_id))
        .unwrap_or_default();
    if let Some(child) = children.first()
        && !chain.is_empty()
    {
        // A native child keeps its call's model and effort, and a later run
        // resolves them to the chain its first run took
        // (`docs/site/specs/session-setup.md` section 4.1).
        let engine = &fixture.engine;
        let projection = engine.inner.store.get(child.session_id).expect("child");
        let asked = cookie_agent_protocol::JobModel {
            model: arguments["model"].as_str().map(str::to_owned),
            effort: arguments["effort"].as_i64().filter(|effort| *effort >= 0),
        };
        let asked = (asked.model.is_some() || asked.effort.is_some()).then_some(asked);
        assert_eq!(
            projection
                .settings()
                .model
                .as_ref()
                .and_then(|model| model.choice.clone()),
            asked
        );
        let requested = engine
            .session_model_selection(child.session_id)
            .expect("selection");
        let choice = crate::runtime::model_loop::session_choice(&projection, &requested);
        let (later, _) = engine
            .freeze_delegated_selection(
                &projection,
                &requested,
                choice.as_ref(),
                crate::policy::ResultLimits::from_config(&engine.inner.config.load().runtime),
                &crate::permissions::MemoryVariables::default(),
            )
            .expect("a later run's policy");
        let later = later
            .selected_suffix
            .iter()
            .map(|binding| binding.selection.clone())
            .collect::<Vec<_>>();
        assert_eq!(show(&later), chain);
    }
    let listing = fixture
        .engine
        .list_subagents_text(
            parent,
            &crate::runtime::delegation::listing::SubagentGroup::DEFAULT,
            cookie_agent_runtime_api::text_tools::LineRequest::new(None, Some(2000)).unwrap(),
        )
        .expect("listing");
    fixture.engine.shutdown().await;
    (chain, read_back, listing)
}

/// The chain admission resolves now for a session's creation selection and
/// model choice: what its first run started on, as a log of history format 9
/// records no chain (setup spec, 5.3).
pub(super) fn frozen_chain(fixture: &Fixture, child: SessionId) -> Vec<String> {
    let engine = &fixture.engine;
    let projection = engine.inner.store.get(child).expect("child");
    let creation = &projection.meta.creation_selection;
    let choice = crate::runtime::model_loop::session_choice(&projection, creation);
    let memory = engine.memory_variables(child);
    let (policy, _) = match &projection.meta.origin {
        cookie_agent_protocol::SessionOrigin::Root => {
            engine.freeze_root_selection(creation, false, choice.as_ref(), &memory)
        }
        cookie_agent_protocol::SessionOrigin::Delegated { .. } => engine
            .freeze_delegated_selection(
                &projection,
                creation,
                choice.as_ref(),
                crate::policy::ResultLimits::from_config(&engine.inner.config.load().runtime),
                &memory,
            ),
    }
    .expect("the creation's policy");
    policy
        .selected_suffix
        .iter()
        .map(|binding| match &binding.selection.variant {
            Some(variant) => format!("{}@{variant}", binding.selection.model),
            None => binding.selection.model.to_string(),
        })
        .collect()
}

/// The levels of `a-model` and `c-model`, least thinking first, as the
/// engine lists them.
pub(super) async fn levels() -> (Vec<String>, Vec<String>) {
    let fixture = fixture("http://127.0.0.1:9/v1").await;
    let runtime = fixture.engine.current_runtime();
    let of = |model: &str| level_names(&runtime, &model.parse().unwrap());
    let levels = (of(A), of(C));
    drop(runtime);
    fixture.engine.shutdown().await;
    levels
}

/// The models of `chain` without their variants.
fn models(chain: &[String]) -> Vec<&str> {
    chain
        .iter()
        .map(|entry| entry.split('@').next().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_freezes_the_chain_and_levels_its_call_asked_for() {
    let (chain, read_back, listing) = delegate(
        async |_| {},
        "worker",
        serde_json::json!({"model": C, "effort": 75}),
    )
    .await;
    // `c-model` is in the worker's chain: it runs first, at its third level
    // of four, and the fallback `a-model` on the second of its three.
    let (levels_a, levels_c) = levels().await;
    assert_eq!(
        chain,
        [
            format!("{C}@{}", levels_c[2]),
            format!("{A}@{}", levels_a[1])
        ]
    );
    assert!(
        read_back.contains(&format!(
            "started on {C} at {} (effort 75 of {}).",
            levels_c[2],
            levels_c.join(", ")
        )),
        "{read_back}"
    );
    // The subagent's row names the model and level it last ran on.
    assert!(
        listing.contains(&format!("{C} at {}", levels_c[2])),
        "{listing}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_outside_the_agents_chain_runs_first_and_the_chain_stays_behind_it() {
    let (chain, read_back, _) =
        delegate(async |_| {}, "worker", serde_json::json!({"model": Z})).await;
    assert_eq!(models(&chain), [Z, A, C]);
    assert!(
        read_back.contains(&format!("started on {Z}")),
        "{read_back}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_resolves_to_its_fields_list_at_the_call() {
    let (chain, _, _) = delegate(
        async |fixture| set_field(fixture, "small_model", serde_json::json!([C, Z])).await,
        "worker",
        serde_json::json!({"model": "small_model"}),
    )
    .await;
    assert_eq!(models(&chain), [C, Z, A]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_with_no_models_applies_the_rules_over_its_parents_chain() {
    let (chain, _, _) = delegate(
        async |_| {},
        "plain",
        serde_json::json!({"model": C, "effort": 0}),
    )
    .await;
    // The parent runs a then z; `c-model` goes in front of both.
    assert_eq!(models(&chain), [C, A, Z]);
    let (levels_a, levels_c) = levels().await;
    assert_eq!(chain[0], format!("{C}@{}", levels_c[0]));
    assert_eq!(chain[1], format!("{A}@{}", levels_a[0]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_that_does_not_resolve_fails_the_call_with_what_is_taken() {
    // The child never runs: the parent reads the refusal back.
    let (endpoint, responses, captured) = scripted_channel_server(2).await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "delegate this task",
            scripted_tool_body(
                "delegate-call",
                "delegate_subagent",
                serde_json::json!({
                    "agent": "worker",
                    "description": "Scripted child",
                    "prompt": "scripted child task",
                    "model": "custom.test/c",
                }),
            ),
        ))
        .unwrap();
    responses
        .send(MatchedScriptedResponse::last_message_role(
            "tool",
            scripted_text_body("parent done"),
        ))
        .unwrap();
    let fixture = fixture(&endpoint).await;
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection(A))
        .unwrap()
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent,
                client_run_id: ClientRunId::new("delegate-model-bad").unwrap(),
                selection: selection(A),
                content: "delegate this task".into(),
            },
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    wait_for_session_not_running(&fixture.engine, parent).await;
    let requests = with_watchdog("captured requests", captured).await.unwrap();
    let read_back = request_body(requests.last().unwrap()).to_string();
    assert!(
        read_back.contains("is not a connected model"),
        "{read_back}"
    );
    assert!(
        read_back.contains("Closest: custom.test/c-model"),
        "{read_back}"
    );
    assert!(fixture.engine.children(parent).unwrap().is_empty());
    fixture.engine.shutdown().await;
}

/// A delegation that waits in the queue froze the chain its call asked for
/// when it was admitted, and starts on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_delegation_starts_on_what_its_call_asked_for() {
    let (endpoint, server) =
        scripted_queued_delegation_server_with(serde_json::json!({"model": Z, "effort": 100}))
            .await;
    let fixture = fixture(&endpoint).await;
    fixture.engine.register_tool_provider(
        crate::ToolLayer::Base,
        Arc::new(TestDelegateProvider {
            engine: fixture.engine.clone(),
        }),
    );
    let parent = fixture
        .engine
        .create_session(selection(A))
        .unwrap()
        .session_id;
    fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: parent,
                client_run_id: ClientRunId::new("delegate-model-queued").unwrap(),
                selection: selection(A),
                content: "launch five background children".into(),
            },
            EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    await_projection(&fixture.engine, parent, "five finished children", |_| {
        fixture
            .engine
            .children(parent)
            .expect("children")
            .iter()
            .filter(|child| child.status == cookie_agent_protocol::SessionStatus::Completed)
            .count()
            == 5
    })
    .await;
    let asked = fixture
        .engine
        .children(parent)
        .unwrap()
        .into_iter()
        .filter(|child| {
            frozen_chain(&fixture, child.session_id)
                .first()
                .map(String::as_str)
                == Some(Z)
        })
        .collect::<Vec<_>>();
    assert_eq!(asked.len(), 1, "only the queued call named a model");
    let ran = fixture
        .engine
        .session_model_selection(asked[0].session_id)
        .unwrap()
        .model;
    assert_eq!(ran.model.to_string(), Z);
    with_watchdog("server completion", server).await.unwrap();
    fixture.engine.shutdown().await;
}

/// Every run resolves its session's model choice over the agent's current
/// list: the choice's model in front, each model at the level its effort
/// gives it (`docs/site/specs/session-setup.md` section 4.1).
#[tokio::test]
async fn a_run_resolves_its_sessions_model_choice_over_the_agents_current_list() {
    let fixture = fixture("http://127.0.0.1:9/v1").await;
    let runtime = fixture.engine.current_runtime();
    let least = level_names(&runtime, &A.parse().expect("model"))
        .into_iter()
        .next()
        .expect("a level");
    let registry = runtime.agents_for_preset(None).expect("agents");
    let agent = crate::policy::resolve_agent(&registry, &AgentId::new("primary").expect("agent"))
        .expect("primary");
    let choice = cookie_agent_protocol::JobModel {
        model: Some(Z.to_owned()),
        effort: Some(0),
    };
    let chosen = fixture.engine.choice_chain(&runtime, agent, &choice);
    assert_eq!(chosen[0].model.to_string(), Z, "the choice's model first");
    assert!(
        chosen.contains(&ModelSelection {
            model: A.parse().expect("model"),
            variant: Some(least.parse().expect("variant")),
        }),
        "{chosen:?}"
    );
    let policy = crate::policy::freeze_root_agent_policy(
        agent,
        Arc::clone(&registry),
        Arc::clone(&runtime),
        &chosen[0],
        Some(&chosen),
        3,
        crate::policy::ResultLimits {
            tool_output: crate::preview::PreviewLimits::halves(2_000, 50 * 1024),
        },
        fixture.config.runtime.model_retry,
        &crate::permissions::MemoryVariables::default(),
    )
    .expect("policy");
    let chain = policy
        .selected_suffix
        .iter()
        .map(|binding| binding.selection.clone())
        .collect::<Vec<_>>();
    assert_eq!(chain, chosen);
    drop(runtime);
    fixture.engine.shutdown().await;
}
