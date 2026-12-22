//! The model and effort of a cron job's or webhook's new-session template
//! (`docs/site/specs/delegate-model-effort.md` section 8): stored as
//! written, checked when set, resolved at every fire, and a model gone by
//! then runs the agent's own chain with a notice.

use cookie_agent_protocol::{
    CronAgentActor, CronTarget, CronTemplate, CronUpdateParams, EventPayload, JobModel, SessionId,
    WebhookCreateParams, WebhookTarget, WebhookTemplate,
};

use super::crons::{await_job, daily, fire_now};
use super::delegate_model::{A, C, Z, fixture, frozen_chain, levels, selection, set_field};
use super::support::*;
use crate::runtime::cron::api::CronRequester;
use crate::{Engine, crons::StoredOutcome};

/// A job that keeps running, so its fires can be read.
fn params(
    prompt: &str,
    schedule: cookie_agent_protocol::CronSchedule,
    target: CronTarget,
) -> cookie_agent_protocol::CronCreateParams {
    cookie_agent_protocol::CronCreateParams {
        max_runs: Some(cookie_agent_protocol::CronMaxRuns::Unlimited),
        ..super::crons::params(prompt, schedule, target)
    }
}

fn choice(model: Option<&str>, effort: Option<i64>) -> Option<JobModel> {
    Some(JobModel {
        model: model.map(str::to_owned),
        effort,
    })
}

fn template(model: Option<JobModel>) -> CronTemplate {
    CronTemplate {
        model,
        ..CronTemplate::for_agent("primary".parse().unwrap())
    }
}

/// The session the job's next fire creates, and the chain it froze.
async fn fire(
    fixture: &Fixture,
    id: &cookie_agent_protocol::CronJobId,
) -> (SessionId, Vec<String>) {
    let engine = &fixture.engine;
    let before = engine
        .cron_store()
        .job(id)
        .map_or(0, |job| job.history.len());
    fire_now(engine, id).await;
    let job = await_job(engine, id, "the fire's session", |job| {
        job.history.len() > before
            && job.history.last().is_some_and(|fire| {
                fire.session_id.is_some() && fire.outcome != StoredOutcome::Pending
            })
    })
    .await;
    let session = job.history.last().unwrap().session_id.unwrap();
    (session, frozen_chain(fixture, session))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_and_an_effort_are_stored_as_written_and_resolved_at_every_fire() {
    let (endpoint, _responses, _captured) = scripted_channel_server(0).await;
    let fixture = fixture(&endpoint).await;
    let (levels_a, levels_c) = levels().await;
    let engine = &fixture.engine;
    let session = engine.create_session(selection(A)).unwrap().session_id;
    let agent = CronRequester::Agent(CronAgentActor {
        agent: "primary".parse().unwrap(),
        session,
    });

    // A model key at the top of its levels: it runs first, the agent's
    // chain behind it, each model at the level 100 lands on.
    let written = choice(Some(C), Some(100));
    let job = engine
        .create_cron_as(
            agent.clone(),
            params("Run.", daily(), CronTarget::New(template(written.clone()))),
        )
        .await
        .expect("created");
    let CronTarget::New(stored) = &job.target else {
        panic!("a new-session target");
    };
    assert_eq!(stored.model, written, "stored as written");
    let (_, chain) = fire(&fixture, &job.id).await;
    assert_eq!(
        chain,
        [
            format!("{C}@{}", levels_c[3]),
            format!("{A}@{}", levels_a[2]),
            Z.to_owned()
        ]
    );

    // A name follows config.toml at each fire.
    let named = engine
        .create_cron_as(
            agent.clone(),
            params(
                "Run.",
                daily(),
                CronTarget::New(template(choice(Some("small_model"), None))),
            ),
        )
        .await;
    assert!(named.is_err(), "small_model is unset");
    set_field(&fixture, "small_model", serde_json::json!(C)).await;
    let job = engine
        .create_cron_as(
            agent.clone(),
            params(
                "Run.",
                daily(),
                CronTarget::New(template(choice(Some("small_model"), Some(0)))),
            ),
        )
        .await
        .expect("created");
    let (_, chain) = fire(&fixture, &job.id).await;
    assert_eq!(chain[0], format!("{C}@{}", levels_c[0]), "{chain:?}");
    // Another fire after config.toml changed: the name follows it.
    set_field(&fixture, "small_model", serde_json::json!(Z)).await;
    engine.delete_cron(job.id.clone()).await.unwrap();
    let job = engine
        .create_cron_as(
            agent.clone(),
            params(
                "Run.",
                daily(),
                CronTarget::New(template(choice(Some("small_model"), Some(0)))),
            ),
        )
        .await
        .expect("created");
    let (_, chain) = fire(&fixture, &job.id).await;
    assert_eq!(chain[0], Z, "{chain:?}");

    // An effort alone runs the agent's own chain at that effort.
    let job = engine
        .create_cron_as(
            agent,
            params(
                "Run.",
                daily(),
                CronTarget::New(template(choice(None, Some(50)))),
            ),
        )
        .await
        .expect("created");
    let (_, chain) = fire(&fixture, &job.id).await;
    assert_eq!(chain, [format!("{A}@{}", levels_a[1]), Z.to_owned()]);
    fixture.engine.shutdown().await;
}

/// The chain a later run of `session` freezes now, as its admission does.
fn later_chain(fixture: &Fixture, session: SessionId) -> Vec<String> {
    let engine = &fixture.engine;
    let projection = engine.inner.store.get(session).expect("session");
    let selection = engine.session_model_selection(session).expect("selection");
    let choice = crate::runtime::model_loop::session_choice(&projection, &selection);
    let (policy, _) = engine
        .freeze_root_selection(
            &selection,
            true,
            choice.as_ref(),
            &crate::permissions::MemoryVariables::default(),
        )
        .expect("a later run's policy");
    policy
        .selected_suffix
        .iter()
        .map(|binding| match &binding.selection.variant {
            Some(variant) => format!("{}@{variant}", binding.selection.model),
            None => binding.selection.model.to_string(),
        })
        .collect()
}

/// A fire's session keeps the job's model and effort in its settings, and
/// every later run resolves them again, so a name follows config.toml
/// there too; a client's pick replaces them
/// (`docs/site/specs/session-setup.md` section 4.1).
#[tokio::test(flavor = "multi_thread")]
async fn a_fires_session_resolves_the_jobs_choice_at_every_run() {
    let (endpoint, _responses, _captured) = scripted_channel_server(0).await;
    let fixture = fixture(&endpoint).await;
    let (_, levels_c) = levels().await;
    let engine = &fixture.engine;
    let session = engine.create_session(selection(A)).unwrap().session_id;
    let agent = CronRequester::Agent(CronAgentActor {
        agent: "primary".parse().unwrap(),
        session,
    });
    set_field(&fixture, "small_model", serde_json::json!(C)).await;
    let written = choice(Some("small_model"), Some(0));
    let job = engine
        .create_cron_as(
            agent,
            params("Run.", daily(), CronTarget::New(template(written.clone()))),
        )
        .await
        .expect("created");
    let (fired, chain) = fire(&fixture, &job.id).await;
    assert_eq!(chain[0], format!("{C}@{}", levels_c[0]), "{chain:?}");
    let model = engine
        .inner
        .store
        .get(fired)
        .unwrap()
        .settings()
        .model
        .clone()
        .expect("the fire's model");
    assert_eq!(model.choice, written);
    assert_eq!(model.selection.model.model.to_string(), C);
    assert_eq!(later_chain(&fixture, fired), chain, "resolved the same now");

    // The session keeps its model; the name's models follow it.
    set_field(&fixture, "small_model", serde_json::json!(Z)).await;
    let later = later_chain(&fixture, fired);
    assert_eq!(later[0], chain[0]);
    assert_eq!(later[1], Z, "{later:?}");

    engine
        .select_model(
            fired,
            selection(A),
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .expect("a pick");
    let model = engine
        .inner
        .store
        .get(fired)
        .unwrap()
        .settings()
        .model
        .clone();
    assert_eq!(
        model.and_then(|model| model.choice),
        None,
        "a pick drops it"
    );
    fixture.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_value_is_refused_at_the_call_and_a_client_edit_replaces_an_agents_choice() {
    let (endpoint, _responses, _captured) = scripted_channel_server(0).await;
    let fixture = fixture(&endpoint).await;
    let engine = &fixture.engine;
    let session = engine.create_session(selection(A)).unwrap().session_id;
    let agent = CronRequester::Agent(CronAgentActor {
        agent: "primary".parse().unwrap(),
        session,
    });
    for bad in [
        choice(Some("custom.test/nope"), None),
        choice(Some(C), Some(101)),
        choice(Some("utility_model"), None),
    ] {
        let refused = engine
            .create_cron_as(
                agent.clone(),
                params("Run.", daily(), CronTarget::New(template(bad.clone()))),
            )
            .await
            .expect_err("a bad choice");
        assert!(refused.to_string().contains("target"), "{bad:?}: {refused}");
    }
    let refused = engine
        .create_cron_as(
            agent.clone(),
            params(
                "Run.",
                daily(),
                CronTarget::New(template(choice(Some("custom.test/nope"), None))),
            ),
        )
        .await
        .expect_err("an unknown model");
    assert!(
        refused.to_string().contains("custom.test/c-model"),
        "{refused}"
    );

    // The last write wins: the agent's choice, then the user's.
    let job = engine
        .create_cron_as(
            agent.clone(),
            params(
                "Run.",
                daily(),
                CronTarget::New(template(choice(Some(C), Some(25)))),
            ),
        )
        .await
        .expect("created");
    let mut update = CronUpdateParams::new(job.id.clone());
    update.target = Some(CronTarget::New(template(choice(Some(Z), None))));
    let updated = engine.update_cron(update).await.expect("a client edit");
    let CronTarget::New(stored) = &updated.target else {
        panic!("a new-session target");
    };
    assert_eq!(stored.model, choice(Some(Z), None));
    // Disabling a job whose model is gone is not blocked by the model.
    engine
        .crons_now({
            let id = job.id.clone();
            move |_, jobs| {
                let job = jobs.iter_mut().find(|job| job.id == id).unwrap();
                if let crate::crons::StoredTarget::New(template) = &mut job.target {
                    template.model = choice(Some("custom.test/gone"), None);
                }
                Ok(())
            }
        })
        .unwrap();
    let mut disable = CronUpdateParams::new(job.id.clone());
    disable.enabled = Some(false);
    engine.update_cron(disable).await.expect("disabled");
    fixture.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_gone_by_a_fire_runs_the_agents_chain_with_a_notice() {
    let (endpoint, _responses, _captured) = scripted_channel_server(0).await;
    let fixture = fixture(&endpoint).await;
    let (levels_a, _) = levels().await;
    let engine = &fixture.engine;
    let job = engine
        .create_cron(params(
            "Run.",
            daily(),
            CronTarget::New(template(choice(Some(C), Some(100)))),
        ))
        .await
        .expect("created");
    engine
        .crons_now({
            let id = job.id.clone();
            move |_, jobs| {
                let job = jobs.iter_mut().find(|job| job.id == id).unwrap();
                if let crate::crons::StoredTarget::New(template) = &mut job.target {
                    template.model = choice(Some("custom.test/gone"), Some(100));
                }
                Ok(())
            }
        })
        .unwrap();
    let (session, chain) = fire(&fixture, &job.id).await;
    // The agent's own chain, at the effort the job still asks for.
    assert_eq!(chain, [format!("{A}@{}", levels_a[2]), Z.to_owned()]);
    let notices = engine
        .inner
        .store
        .get(session)
        .unwrap()
        .log
        .events()
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Diagnostic { message, .. } if message.contains("custom.test/gone") => {
                Some(message.clone())
            }
            _ => None,
        })
        .count();
    assert_eq!(notices, 1);
    fixture.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_webhook_template_takes_the_same_field() {
    let (endpoint, _responses, _captured) = scripted_channel_server(0).await;
    let fixture = fixture(&endpoint).await;
    let engine = &fixture.engine;
    let mut bad = WebhookTemplate::for_agent("primary".parse().unwrap());
    bad.model = choice(Some("custom.test/nope"), None);
    assert!(
        engine
            .create_webhook(WebhookCreateParams::new(WebhookTarget::New(bad)))
            .await
            .is_err()
    );
    let mut good = WebhookTemplate::for_agent("primary".parse().unwrap());
    good.model = choice(Some(C), Some(0));
    let created = engine
        .create_webhook(WebhookCreateParams::new(WebhookTarget::New(good.clone())))
        .await
        .expect("created");
    let WebhookTarget::New(stored) = &created.webhook.target else {
        panic!("a new-session target");
    };
    assert_eq!(stored.model, good.model);
    let reply = engine
        .receive_webhook(
            &created.webhook.url_token,
            crate::WebhookRequest {
                method: "POST".into(),
                headers: Vec::new(),
                body: b"{}".to_vec(),
            },
        )
        .await;
    assert_eq!(reply.status, 202, "{reply:?}");
    let session = with_watchdog("the webhook's session", async {
        loop {
            if let Some(hook) = engine.inner.webhooks.webhook(&created.webhook.id)
                && let Some(session) = hook.events.last().and_then(|event| event.session_id)
            {
                return session;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    let (_, levels_c) = levels().await;
    assert_eq!(
        frozen_chain(&fixture, session)[0],
        format!("{C}@{}", levels_c[0])
    );
    fixture.engine.shutdown().await;
}

#[test]
fn an_update_names_neither_only_the_model_or_only_the_effort() {
    use crate::cron_tools::{job_model, merged_job_model};
    let stored = choice(Some("small_model"), Some(25));
    let built =
        |model: Option<&str>, effort: i64| job_model(model.map(str::to_owned), effort).unwrap();
    // Neither: kept.
    assert_eq!(
        merged_job_model(false, false, built(None, -1), stored.clone()),
        stored
    );
    // A model replaces the model and the effort.
    assert_eq!(
        merged_job_model(
            true,
            false,
            built(Some("utility_model"), -1),
            stored.clone()
        ),
        choice(Some("utility_model"), None)
    );
    assert_eq!(
        merged_job_model(true, true, built(Some("utility_model"), 60), stored.clone()),
        choice(Some("utility_model"), Some(60))
    );
    // Only an effort keeps the model.
    assert_eq!(
        merged_job_model(false, true, built(None, 80), stored.clone()),
        choice(Some("small_model"), Some(80))
    );
    // With no model stored, the effort stands alone.
    assert_eq!(
        merged_job_model(false, true, built(None, 80), None),
        choice(None, Some(80))
    );
    // -1, and any negative number, name no effort; above 100 is refused.
    assert_eq!(built(None, -1), None);
    assert_eq!(built(Some("x/y"), -5), choice(Some("x/y"), None));
    assert!(job_model(None, 101).is_err());
}

#[test]
fn a_model_beside_the_target_is_refused_for_an_existing_session() {
    use crate::cron_tools::refuse_loose_model;
    let refused = refuse_loose_model(
        &serde_json::json!({"prompt": "x", "target": "self", "model": "small_model"}),
        "job",
    )
    .unwrap_err()
    .to_string();
    assert!(refused.contains("existing session"), "{refused}");
    assert!(refused.contains("`new` target"), "{refused}");
    let inside = refuse_loose_model(
        &serde_json::json!({"target": {"new": {}}, "effort": 5}),
        "job",
    )
    .unwrap_err()
    .to_string();
    assert!(inside.contains("inside the `new` target"), "{inside}");
    assert!(
        refuse_loose_model(
            &serde_json::json!({"target": {"new": {"effort": 5}}}),
            "job"
        )
        .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cron_run_takes_the_templates_model_unless_it_is_gone() {
    let (endpoint, _responses, _captured) = scripted_channel_server(0).await;
    let fixture = fixture(&endpoint).await;
    let engine: &Engine = &fixture.engine;
    let stored = |model: Option<JobModel>| crate::crons::StoredTemplate::from(template(model));
    assert_eq!(
        engine.job_delegation_choice(&stored(choice(Some(C), Some(40)))),
        (Some(C.to_owned()), Some(40))
    );
    assert_eq!(
        engine.job_delegation_choice(&stored(choice(Some("custom.test/gone"), Some(40)))),
        (None, Some(40))
    );
    assert_eq!(engine.job_delegation_choice(&stored(None)), (None, None));
    fixture.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agent_takes_the_model_and_maps_the_effort_when_it_starts() {
    let acp = super::acp::acp_fixture(&[], &[]).await;
    let engine = &acp.engine();
    let acp_template = |model: Option<JobModel>| CronTemplate {
        model,
        ..CronTemplate::for_agent(super::acp::agent_id())
    };
    // Its values are not known before it first starts: any is accepted, and
    // a cookie model is refused.
    let job = engine
        .create_cron(params(
            "Run.",
            daily(),
            CronTarget::New(acp_template(choice(Some("large"), Some(100)))),
        ))
        .await
        .expect("an agent never started takes what it is given");
    assert!(
        engine
            .create_cron(params(
                "Run.",
                daily(),
                CronTarget::New(acp_template(choice(Some("default_model"), None))),
            ))
            .await
            .is_err()
    );
    fire_now(engine, &job.id).await;
    let set = with_watchdog("the agent's options", async {
        loop {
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
            if set.iter().any(|(id, _)| id == "reasoning_effort") {
                return set;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        set.contains(&("model".to_owned(), "large".to_owned())),
        "{set:?}"
    );
    assert!(
        set.contains(&("reasoning_effort".to_owned(), "high".to_owned())),
        "{set:?}"
    );
    // Its values are known now: one it does not offer is refused.
    let refused = engine
        .create_cron(params(
            "Run.",
            daily(),
            CronTarget::New(acp_template(choice(Some("huge"), None))),
        ))
        .await
        .expect_err("an unknown value");
    assert!(refused.to_string().contains("small"), "{refused}");
    engine
        .create_cron(params(
            "Run.",
            daily(),
            CronTarget::New(acp_template(choice(Some("small"), Some(0)))),
        ))
        .await
        .expect("a value it offers");
}
