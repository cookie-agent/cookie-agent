//! The model choice of a new-session job or webhook
//! (`docs/site/specs/delegate-model-effort.md` section 8): checked when a
//! call or a client sets it, resolved at every fire or request, and a model
//! that is gone by then runs the agent's own chain with a notice.

use cookie_agent_protocol::{AcpConfigOption, JobModel, ModelSelection, RunSelection, SessionId};

use crate::crons::StoredTemplate;
use crate::runtime::{Engine, EngineError, delegation::model_choice};

/// What a fire or request starts its session with.
pub(crate) struct JobChoice {
    pub(crate) selection: RunSelection,
    /// The job's model and effort, which the session's settings keep and
    /// every run resolves again ([`Engine::choice_chain`]), for a native
    /// agent when the job chose anything.
    pub(crate) model: Option<JobModel>,
    /// For an ACP agent: the model and effort it is asked for when it
    /// starts.
    pub(crate) acp: Option<(Option<String>, Option<i64>)>,
    /// Why the job's model was not used.
    pub(crate) notice: Option<String>,
}

/// The values an ACP agent last offered, on `chosen` or, without one, the
/// first runtime that has them.
fn known_options(
    offers: &crate::runtime_snapshot::AcpOffers,
    chosen: Option<&cookie_agent_protocol::RuntimeId>,
) -> Vec<AcpConfigOption> {
    offers
        .offers
        .iter()
        .filter(|offer| chosen.is_none_or(|chosen| &offer.runtime == chosen))
        .find(|offer| !offer.known.options.is_empty())
        .map(|offer| offer.known.options.clone())
        .unwrap_or_default()
}

impl Engine {
    /// Checks the model choice of `template` as `delegate_subagent` checks
    /// its arguments: the effort is in range, and the model is one its agent
    /// takes. `Err` says what was wrong and what is accepted.
    pub(crate) fn check_job_model(&self, template: &StoredTemplate) -> Result<(), String> {
        let Some(JobModel { model, effort }) = &template.model else {
            return Ok(());
        };
        if let Some(effort) = effort
            && *effort > cookie_agent_protocol::EFFORT_MAX
        {
            return Err(format!(
                "effort {effort} is out of range: pass 0 to {max} (0 the model's least thinking, {max} its most), or leave it out for each model's default level",
                max = cookie_agent_protocol::EFFORT_MAX
            ));
        }
        let Some(model) = model.as_deref() else {
            return Ok(());
        };
        let runtime = self.current_runtime();
        let agents = runtime
            .agents_for_preset(template.preset.as_deref())
            .map_err(|error| error.to_string())?;
        let Some(agent) = agents.get(&template.agent) else {
            return Ok(());
        };
        if let Some(offers) = &agent.acp {
            return model_choice::check_acp_model(
                &runtime,
                agent.document.id.as_str(),
                model,
                &known_options(offers, template.acp_runtime.as_ref()),
            );
        }
        let base = crate::policy::available_chain(agent, &runtime).collect();
        model_choice::native_chain(
            &runtime,
            crate::runtime_snapshot::ModelVariables::of(&self.inner.config.load().runtime),
            base,
            Some(model),
        )
        .map(|_| ())
    }

    /// What a fire or request of `template` starts with: its agent, and the
    /// model and effort resolved now (section 8.2). A model that is no longer
    /// takable runs the agent's own chain, with `notice` saying so (section
    /// 8.3).
    pub(crate) fn template_choice(
        &self,
        template: &StoredTemplate,
    ) -> Result<JobChoice, EngineError> {
        let runtime = self.current_runtime();
        let agents = runtime.agents_for_preset(template.preset.as_deref())?;
        let agent = crate::policy::resolve_agent(&agents, &template.agent)?;
        if !agent.runnable_as_root {
            return Err(EngineError::DisabledAgent(template.agent.clone()));
        }
        let wanted = template.model.clone().unwrap_or_default();
        let effort = wanted.effort.filter(|effort| *effort >= 0);
        let mut notice = None;
        // An ACP agent chooses its own model; the choice goes to its options
        // when it starts.
        if let Some(offers) = &agent.acp {
            let mut model = wanted.model.clone();
            if let Some(written) = &model
                && let Err(why) = model_choice::check_acp_model(
                    &runtime,
                    agent.document.id.as_str(),
                    written,
                    &known_options(offers, template.acp_runtime.as_ref()),
                )
            {
                notice = Some(format!(
                    "The job's model `{written}` is not taken now ({why}); this session runs on the agent's own model."
                ));
                model = None;
            }
            return Ok(JobChoice {
                selection: RunSelection {
                    agent: template.agent.clone(),
                    model: cookie_agent_protocol::acp_model_selection(&template.agent),
                    preset: template.preset.clone(),
                    acp_runtime: template.acp_runtime.clone(),
                },
                model: None,
                acp: (model.is_some() || effort.is_some()).then_some((model, effort)),
                notice,
            });
        }
        if crate::policy::available_chain(agent, &runtime)
            .next()
            .is_none()
        {
            return Err(EngineError::NoRunnableModel);
        }
        if let Some(model) = &wanted.model
            && let Err(why) = model_choice::native_chain(
                &runtime,
                crate::runtime_snapshot::ModelVariables::of(&self.inner.config.load().runtime),
                Vec::new(),
                Some(model),
            )
        {
            notice = Some(format!(
                "The job's model `{model}` is not available now ({why}); this session runs on the agent's own models."
            ));
        }
        let chain = self.choice_chain(&runtime, agent, &wanted);
        Ok(JobChoice {
            selection: RunSelection {
                agent: template.agent.clone(),
                model: chain[0].clone(),
                preset: template.preset.clone(),
                acp_runtime: None,
            },
            model: template.model.clone(),
            acp: None,
            notice,
        })
    }

    /// The chain `choice` resolves to now for a native `agent`
    /// (`docs/site/specs/session-setup.md` section 4.1): its `model` moved to
    /// the front of the agent's current list, or the list as it is when that
    /// model is not taken now, each model at the level its `effort` gives it.
    /// Empty only for an agent with no available model.
    pub(crate) fn choice_chain(
        &self,
        runtime: &crate::runtime_snapshot::PublishedRuntime,
        agent: &crate::runtime_snapshot::ResolvedAgent,
        choice: &JobModel,
    ) -> Vec<ModelSelection> {
        let base = crate::policy::available_chain(agent, runtime).collect::<Vec<_>>();
        let mut chain = model_choice::native_chain(
            runtime,
            crate::runtime_snapshot::ModelVariables::of(&self.inner.config.load().runtime),
            base.clone(),
            choice.model.as_deref(),
        )
        .unwrap_or(base);
        if let Some(effort) = choice.effort.filter(|effort| *effort >= 0) {
            model_choice::apply_effort(runtime, &mut chain, effort);
        }
        chain
    }

    /// Hands what a fire's session needs beyond its creation: the ACP choice
    /// the agent applies when it starts, and the notice naming a model that
    /// was gone.
    pub(crate) async fn finish_job_session(&self, session: SessionId, choice: &JobChoice) {
        if let Some(acp) = &choice.acp {
            self.inner
                .delegation
                .job_acp_choices
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(session, acp.clone());
        }
        if let Some(notice) = &choice.notice {
            let _ = self
                .append(
                    session,
                    None,
                    cookie_agent_protocol::EventOrigin::new("engine:cron")
                        .expect("static event origin is valid"),
                    cookie_agent_protocol::EventPayload::Diagnostic {
                        source: cookie_agent_protocol::DiagnosticSource::engine("cron")
                            .expect("static diagnostic source is valid"),
                        kind: cookie_agent_protocol::DiagnosticKind::new("job_model")
                            .expect("static diagnostic kind is valid"),
                        message: notice.clone(),
                        count: None,
                        detail: None,
                    },
                )
                .await;
        }
    }

    /// The `model` and `effort` of `template` for a `cron_run`'s delegation:
    /// the model dropped when it is no longer takable, the effort as stored.
    pub(crate) fn job_delegation_choice(
        &self,
        template: &StoredTemplate,
    ) -> (Option<String>, Option<i64>) {
        let Some(wanted) = &template.model else {
            return (None, None);
        };
        let model = wanted
            .model
            .clone()
            .filter(|_| self.check_job_model(template).is_ok());
        (model, wanted.effort.filter(|effort| *effort >= 0))
    }
}

impl Engine {
    /// A template's model choice as a tool result shows it: what is stored
    /// and where it lands today (`docs/site/specs/delegate-model-effort.md`
    /// section 8.5), such as `small_model, effort 25: medium on
    /// openai/gpt-6.2-sol`.
    pub(crate) fn job_model_text(
        &self,
        agent: &cookie_agent_protocol::AgentId,
        preset: Option<&str>,
        acp_runtime: Option<&cookie_agent_protocol::RuntimeId>,
        wanted: &JobModel,
    ) -> String {
        let mut label = wanted
            .model
            .clone()
            .unwrap_or_else(|| "the agent's own models".to_owned());
        let effort = wanted.effort.filter(|effort| *effort >= 0);
        if let Some(effort) = effort {
            label.push_str(&format!(", effort {effort}"));
        }
        let runtime = self.current_runtime();
        let found = runtime
            .agents_for_preset(preset)
            .ok()
            .and_then(|agents| agents.get(agent).cloned());
        let Some(found) = found else {
            return label;
        };
        let landing = if let Some(offers) = &found.acp {
            let options = known_options(offers, acp_runtime);
            let level = crate::runtime::acp::options::effort_option(&options)
                .zip(effort)
                .and_then(|(option, effort)| model_choice::acp_effort_value(option, effort));
            match (&wanted.model, level) {
                (_, Some(level)) => format!("{level} on {agent}"),
                (Some(model), None) => format!("{model} on {agent}"),
                (None, None) => return label,
            }
        } else {
            let base = crate::policy::available_chain(&found, &runtime).collect();
            let chain = match &wanted.model {
                Some(model) => model_choice::native_chain(
                    &runtime,
                    crate::runtime_snapshot::ModelVariables::of(&self.inner.config.load().runtime),
                    base,
                    Some(model),
                ),
                None => Ok(base),
            };
            match chain {
                Err(_) => {
                    return format!("{label}: not available now; fires run the agent's own models");
                }
                Ok(chain) => {
                    let Some(first) = chain.first() else {
                        return label;
                    };
                    let levels = model_choice::level_names(&runtime, &first.model);
                    let level = effort
                        .and_then(|effort| {
                            cookie_agent_protocol::effort_level_index(effort, levels.len())
                        })
                        .and_then(|index| levels.get(index).cloned());
                    match level {
                        Some(level) => format!("{level} on {}", first.model),
                        None => format!("on {}", first.model),
                    }
                }
            }
        };
        format!("{label}: {landing}")
    }
}
