use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};

use cookie_agent_protocol::{
    ExtensionAgentBeforeStartParams, ExtensionInterceptionHook, ExtensionToolAfterResultAction,
    ExtensionToolAfterResultParams, ExtensionUserBeforeInputAction, ExtensionUserBeforeInputParams,
    InternalAgentKind, InvocationId, OperationFingerprint, PersistedAssistantPart,
    PluginDiagnosticKind, RunId, RunPreparingStage, RunStartParams, RunStartResult, SafeCode,
    SessionId, SessionOrigin, SessionStatus, Sha256Digest, StreamedOutputKind, ToolCallId,
    ToolCallStart,
};
use futures_util::StreamExt;
use oven_sdk::{ModelError, Request as ModelRequest, ToolDefinition};
use tokio_util::sync::CancellationToken;

use super::{
    ActiveRun, ApprovalToolInput, AttemptTurn, Engine, EngineError, Event,
    MAX_PENDING_PREPARED_TOOLS, ModelApprovalInput, PendingTool, PublishedToolSet, SessionCommand,
    ToolCallFailureCode, ToolFailure, UserInputInterception,
    compaction::CompactionInput,
    event_origin,
    helpers::safe_error,
    prompt_blocks::{PROMPT_BLOCK_SEPARATOR, push_prompt_block},
    tool_execution::fallback_operation_fingerprint,
};
use crate::{
    ToolCall, ToolConcurrency, TurnAgentContext,
    deferred_tools::{DeferralMode, TOOL_CALL},
    events::OutputHub,
    model_bridge::{AbortBridge, TurnAccumulator},
    model_history::{persist_turn, replay_warnings, wire_model},
    model_policy::{
        ErrorPolicy, classify as classify_model_error, standard_retry_budget,
        summary as model_error_summary,
    },
    policy::{self, FrozenRunPolicy, freeze_root_agent_policy, resolve_agent},
};

/// Initial response metadata captured before the provider stream is consumed.
///
/// A normal commit merges this into its turn. An interrupted attempt commits the
/// partial turn it salvaged, so it must merge the same metadata: the response
/// head arrives before streaming, so it is available even when the stream dies
/// mid-flight. A request-level cancel that never reached a response has nothing
/// to merge, and the abort path simply skips it.
struct ResponseTelemetry {
    response_metadata: oven_sdk::ResponseMetadata,
    http_status: Option<u16>,
    request_id: Option<String>,
    provider_metadata: oven_sdk::ProviderMetadata,
}

impl ResponseTelemetry {
    /// Merges the initial response metadata into a turn exactly as a completed
    /// attempt does, without overwriting anything the turn already carries.
    fn merge_into(&self, turn: &mut oven_sdk::CompletedTurn) {
        for (key, value) in &self.response_metadata {
            turn.finish
                .response_metadata
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        if let Some(status) = self.http_status {
            turn.finish
                .response_metadata
                .entry("oven.http_status".into())
                .or_insert_with(|| serde_json::Value::from(status));
        }
        if let Some(request_id) = &self.request_id {
            turn.finish
                .response_metadata
                .entry("oven.request_id".into())
                .or_insert_with(|| serde_json::Value::from(request_id.clone()));
        }
        if !self.provider_metadata.is_empty() {
            turn.finish.provider_metadata.insert(
                "oven.request".into(),
                serde_json::to_value(&self.provider_metadata)
                    .expect("safe request metadata serializes"),
            );
        }
    }
}

/// The model choice of `session` (`docs/site/specs/session-setup.md`
/// section 4.1) that a run asking for `requested` resolves: a cron or
/// webhook template's, or `delegate_subagent`'s, `model` and `effort`. `None`
/// for a session without one, or when `requested` names another agent or
/// preset than the session's own selection.
pub(super) fn session_choice(
    session: &crate::session::SessionProjection,
    requested: &cookie_agent_protocol::RunSelection,
) -> Option<cookie_agent_protocol::JobModel> {
    let model = session.settings().model.as_ref()?;
    (model.selection.agent == requested.agent && model.selection.preset == requested.preset)
        .then(|| model.choice.clone())
        .flatten()
}

impl Engine {
    /// Freezes a root run's policy from `selection`. With `best_effort` (a
    /// selection carried over from the session's history) it is first repaired
    /// against the live runtime (see [`policy::best_effort_root_selection`]);
    /// an explicit request must name things that exist. It falls back along
    /// its agent's current list, or the chain the session's model `choice`
    /// resolves to now ([`session_choice`]). Returns the selection the
    /// policy was actually frozen for. The caller reconciles the provider
    /// store first ([`Self::reconcile_provider_store_off_worker`]).
    pub(super) fn freeze_root_selection(
        &self,
        selection: &cookie_agent_protocol::RunSelection,
        best_effort: bool,
        choice: Option<&cookie_agent_protocol::JobModel>,
        memory: &crate::permissions::MemoryVariables,
    ) -> Result<(FrozenRunPolicy, cookie_agent_protocol::RunSelection), EngineError> {
        let runtime = self.current_runtime();
        let requested = selection.clone();
        let selection = if best_effort {
            policy::best_effort_root_selection(&runtime, selection)?
        } else {
            selection.clone()
        };
        // The choice holds only for the agent and model asked for: one
        // repaired to the agent's current default takes its current chain.
        let choice = choice.filter(|_| {
            selection.agent == requested.agent && selection.model.model == requested.model.model
        });
        let agents = runtime.agents_for_preset(selection.preset.as_deref())?;
        let agent = resolve_agent(&agents, &selection.agent)?;
        if agent.acp.is_some() {
            if !matches!(
                agent.document.frontmatter.mode,
                cookie_agent_config::AgentMode::Primary | cookie_agent_config::AgentMode::All
            ) || !agent.document.frontmatter.enabled
            {
                return Err(EngineError::DisabledAgent(agent.document.id.clone()));
            }
            return policy::freeze_acp_agent_policy(
                agent,
                Arc::clone(&agents),
                Arc::clone(&runtime),
                self.inner.config.load().runtime.delegation.max_depth,
                false,
                policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                self.inner.config.load().runtime.model_retry,
                memory,
            )
            // The runtime chosen for it stays chosen.
            .map(|(policy, mut frozen)| {
                frozen.acp_runtime = selection.acp_runtime.clone();
                (policy, frozen)
            });
        }
        let chosen = choice.map(|choice| self.choice_chain(&runtime, agent, choice));
        let policy = freeze_root_agent_policy(
            agent,
            Arc::clone(&agents),
            runtime,
            &selection.model,
            chosen.as_deref(),
            self.inner.config.load().runtime.delegation.max_depth,
            policy::ResultLimits::from_config(&self.inner.config.load().runtime),
            self.inner.config.load().runtime.model_retry,
            memory,
        )?;
        Ok((policy, selection))
    }

    /// Freezes a later run of a delegated session, re-resolved best-effort
    /// like a root run: its agent by ID in the live registry for its creation
    /// preset (failing with [`EngineError::AgentMissing`] when it is gone),
    /// and its model from the
    /// request, the agent's own chain, or, for an agent that inherits its
    /// parent's model, the first model it inherited at creation that is still
    /// live. A requested model may be any live model: it runs first, then
    /// the agent's current list, or the chain the session's model `choice`
    /// resolves to now ([`session_choice`]); one no longer live gives way to the agent's
    /// current default. Returns the
    /// selection the policy was actually frozen for. The caller reconciles
    /// the provider store first.
    pub(super) fn freeze_delegated_selection(
        &self,
        session: &crate::session::SessionProjection,
        requested: &cookie_agent_protocol::RunSelection,
        choice: Option<&cookie_agent_protocol::JobModel>,
        result_limits: policy::ResultLimits,
        memory: &crate::permissions::MemoryVariables,
    ) -> Result<(FrozenRunPolicy, cookie_agent_protocol::RunSelection), EngineError> {
        let creation = &session.meta.creation_selection;
        let creation_preset = creation.preset.as_deref();
        // The ceiling it was created under, else the configured one.
        let ceiling = session
            .delegation_ceiling()
            .unwrap_or(self.inner.config.load().runtime.delegation.max_depth);
        let runtime = self.current_runtime();
        let agents = runtime
            .agents_for_preset(creation_preset)
            .or_else(|_| runtime.agents_for_preset(None))?;
        // Nothing switches a subagent whose agent is gone to another agent
        // (`docs/site/specs/session-setup.md` section 7).
        if policy::subagent_agent_gone(&agents, &creation.agent) {
            return Err(EngineError::AgentMissing(creation.agent.clone()));
        }
        let agent = agents
            .get(&creation.agent)
            .ok_or(EngineError::NoRunnableModel)?;
        if agent.acp.is_some() {
            return policy::freeze_acp_agent_policy(
                agent,
                Arc::clone(&agents),
                Arc::clone(&runtime),
                ceiling,
                true,
                result_limits,
                self.inner.config.load().runtime.model_retry,
                memory,
            );
        }
        let inherited = session
            .inherited_models()
            .iter()
            .filter_map(|selection| policy::live_model_selection(&runtime, selection))
            .map(|selection| {
                crate::model_snapshots::binding_for_selection(
                    &runtime.current_manifest,
                    &runtime.models,
                    &selection,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        // The session's choice belongs to the agent it was created with.
        let choice = choice.filter(|_| requested.agent == creation.agent);
        let model = if agent.resolved_fallback.is_empty() {
            inherited.first().map(|binding| binding.selection.clone())
        } else {
            policy::live_model_selection(&runtime, &requested.model)
                // Any live model, not only one of the agent's chain
                // (`docs/site/specs/delegate-model-effort.md` section 4.1).
                .filter(|selection| {
                    crate::runtime_snapshot::selection_available(&runtime.models, selection)
                })
                .or_else(|| policy::agent_default_model(&runtime, agent))
        }
        .ok_or(EngineError::NoRunnableModel)?;
        // The agent's current default, taken for a model that is gone, falls
        // back along the agent's current chain.
        // An agent that inherits its parent's models took the choice's chain
        // as those at creation.
        let chosen = choice
            .filter(|_| model.model == requested.model.model && !agent.resolved_fallback.is_empty())
            .map(|choice| self.choice_chain(&runtime, agent, choice));
        let policy = policy::freeze_delegated_agent_policy(
            agent,
            Arc::clone(&agents),
            Arc::clone(&runtime),
            &model,
            &inherited,
            chosen.as_deref(),
            ceiling,
            policy::FreezeOptions {
                result_limits,
                model_retry: self.inner.config.load().runtime.model_retry,
                inherited_authored_caches: None,
            },
            memory,
        )?;
        let selection = cookie_agent_protocol::RunSelection {
            agent: agent.document.id.clone(),
            model,
            preset: agents.preset().map(str::to_owned),
            acp_runtime: None,
        };
        Ok((policy, selection))
    }

    pub(super) async fn start_run_direct(
        &self,
        mut params: RunStartParams,
        origin: cookie_agent_protocol::EventOrigin,
        admission: Option<(InvocationId, u64)>,
        producer_start: bool,
        admitted: Option<tokio::sync::oneshot::Sender<RunId>>,
        queued_seq: Option<u64>,
    ) -> Result<RunStartResult, EngineError> {
        // A restart that is due refuses new runs; one still waiting counts
        // this start until the run is active, where it counts the run.
        let starting = self.begin_run_start()?;
        // Before anything is read from the session: waiting for a runtime
        // change in progress suspends the start.
        self.reconcile_provider_store_off_worker().await?;
        // Each step that keeps the input waiting tells the clients what it
        // waits on (`docs/site/specs/send-feedback.md`).
        let key = params.client_run_id.clone();
        let mcp = RunPreparingStage::ConnectingMcp {};
        self.preparing(
            params.session,
            &key,
            mcp.clone(),
            self.inner.mcp.await_eager_ready(),
        )
        .await;
        self.preparing(
            params.session,
            &key,
            RunPreparingStage::RunningPlugins {},
            self.inner.plugins.await_eager_ready(),
        )
        .await;
        self.prepare_session_runtimes(params.session, &key).await;
        // The servers the session wants connect now, if they have not.
        self.refresh_mcp_wanted();
        self.preparing(params.session, &key, mcp.clone(), async {
            self.inner.mcp.await_eager_ready().await;
            self.await_session_mcp(params.session).await;
        })
        .await;
        if let Some((invocation_id, generation)) = admission
            && !self.admission_generation_live(invocation_id, generation)
        {
            return Err(EngineError::ToolFailed(
                "delegate admission was abandoned or superseded".into(),
            ));
        }
        let session = self.inner.store.get(params.session)?;
        let mut original_input = if producer_start {
            None
        } else {
            match self
                .preparing(
                    params.session,
                    &key,
                    RunPreparingStage::RunningPlugins {},
                    self.intercept_user_input(params.session, params.content),
                )
                .await?
            {
                UserInputInterception::Accepted { content, original } => {
                    params.content = content;
                    original
                }
                UserInputInterception::Handled { reason } => {
                    return Err(EngineError::InputHandled(reason));
                }
            }
        };
        let staged_skill = self.pending_child_skill(params.session);
        let direct_skill = (staged_skill.is_none())
            .then(|| {
                params
                    .content
                    .single_text()
                    .and_then(cookie_agent_protocol::decode_skill_submission)
            })
            .flatten()
            .map(|(name, args, prompt)| {
                params.content = prompt
                    .unwrap_or_else(|| "Apply the loaded skill to the current session.".into())
                    .into();
                (name, args)
            });
        original_input = original_input.filter(|original| original != &params.content);
        // A skill the user cannot invoke is refused before the run starts.
        if let Some((name, args)) = &direct_skill {
            self.prepare_user_skill_invocation(params.session, name, args)?;
        }
        if let Some(run) = session
            .runs
            .values()
            .find(|run| run.client_run_id == params.client_run_id)
        {
            // A run a restart's admission started submitted the input it
            // carried over before this one.
            let submitted = run.input.as_ref() == Some(&params.content)
                || session
                    .log
                    .history_range(..)
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .any(|event| {
                        event.run_id == Some(run.id)
                            && matches!(&event.payload, Event::UserInputSubmitted { content, .. } if content == &params.content)
                    });
            // A retry answers with the run its first try started, on the
            // selection that run started with, whatever fallback or repair
            // moved it to (`docs/site/specs/session-setup.md` section 6.1).
            if !submitted || run.selection.agent != params.selection.agent {
                return Err(EngineError::RunIdempotencyConflict);
            }
            return Ok(RunStartResult { run_id: run.id });
        }
        if session.status == SessionStatus::Running {
            return Err(EngineError::SessionRunning(params.session));
        }
        // After a restart, the notice and the waiting producer messages go
        // before the user's text, and the input the restart carried over
        // between them (`docs/site/specs/restart-recovery.md` section 3). A
        // producer's start does this as it admits.
        let (carried, restart_admission) = if producer_start {
            (Vec::new(), false)
        } else {
            let carried = super::messaging::producers::carried_inputs(&session.log.state());
            let notice = session
                .log
                .state()
                .producers()
                .messages
                .iter()
                .any(|message| {
                    super::messaging::producers::pending(message)
                        && super::messaging::producers::is_restart_notice(message)
                });
            let admission = notice || !carried.is_empty();
            (carried, admission)
        };
        self.resolve_interrupted_direct(params.session).await?;
        let result_limits = policy::ResultLimits::from_config(&self.inner.config.load().runtime);
        let is_root = matches!(session.meta.origin, SessionOrigin::Root);
        let memory_variables = self.memory_variables(params.session);
        let remembered = cookie_agent_protocol::SessionModelState::of_settings(
            session.settings().model.as_ref(),
        );
        let requested = params.selection.clone();
        let mut run_policy = match &session.meta.origin {
            SessionOrigin::Root => {
                // A selection equal to the session's own history (an engine
                // wake-up, or a client continuing where the session left off)
                // falls back best-effort when what it names is gone.
                let history = remembered
                    .selection
                    .clone()
                    .unwrap_or_else(|| session.meta.creation_selection.clone());
                let (policy, selection) = self.freeze_root_selection(
                    &params.selection,
                    params.selection == history,
                    session_choice(&session, &params.selection).as_ref(),
                    &memory_variables,
                )?;
                params.selection = selection;
                policy
            }
            SessionOrigin::Delegated { .. } => {
                let (policy, selection) = self.freeze_delegated_selection(
                    &session,
                    &params.selection,
                    session_choice(&session, &params.selection).as_ref(),
                    result_limits,
                    &memory_variables,
                )?;
                params.selection = selection;
                policy
            }
        };
        // A model gone since the session picked it gives way to its agent's
        // list, which the run says (`docs/site/specs/session-setup.md`
        // section 2, decision 4).
        let model_notice = (requested.agent == params.selection.agent
            && requested.model.model != params.selection.model.model)
            .then(|| {
                format!(
                    "`{}` is not available now, so this run uses `{}`'s models, starting with `{}`.",
                    requested.model.model, params.selection.agent, params.selection.model.model
                )
            });
        let effective = remembered.continuation(
            &params.selection,
            &run_policy
                .selected_suffix
                .iter()
                .map(|binding| binding.selection.clone())
                .collect::<Vec<_>>(),
            params.reset_fallback,
        );
        if effective != params.selection {
            let start = run_policy
                .selected_suffix
                .iter()
                .position(|binding| binding.selection == effective.model)
                .expect("continuation is in the frozen chain");
            run_policy.selected_suffix.drain(..start);
            run_policy.cache_strategies.drain(..start);
            run_policy.agent.selected_suffix_start += start as u32;
            params.selection = effective;
        }
        // An ACP agent takes the run instead of the model loop
        // (`docs/site/specs/acp-agents.md` section 6): it has no model to
        // admit files for, reads its own context files, and composes its
        // own prompt.
        let acp = run_policy.acp_agent().is_some();
        if let Some(offers) = run_policy.acp_agent() {
            self.place_acp_agent(params.session, offers)?;
        }
        // ACP does not validate the files for a model, but their handoff
        // into the submitted input still holds the tree.
        let _acp_input_handoff = if acp && !producer_start {
            Some(self.inner.artifacts.hold(params.session).await)
        } else {
            None
        };
        // The run's model takes the input's files, or nothing is recorded.
        let _input_artifacts = if producer_start || acp {
            None
        } else {
            Some(
                self.admit_input_media(params.session, &params.content)
                    .await?,
            )
        };
        let from_model = session.log.last_run_started().and_then(|_| {
            remembered
                .selection
                .as_ref()
                .map(|selection| selection.model.clone())
        });
        if from_model.as_ref() != Some(&params.selection.model) {
            let context_id = crate::plugin::plugin_context_id();
            for hooked in self
                .inner
                .plugins
                .interception_plugins(ExtensionInterceptionHook::ModelBeforeSelect)
            {
                let plugin = hooked.name.clone();
                let result = self
                    .inner
                    .plugins
                    .intercept_named::<_, cookie_agent_protocol::ExtensionAllowBlockResult>(
                        &plugin,
                        cookie_agent_protocol::PLUGIN_INTERCEPT_MODEL_BEFORE_SELECT_METHOD,
                        &cookie_agent_protocol::ExtensionModelBeforeSelectParams {
                            session_id: params.session,
                            context_id: context_id.clone(),
                            from: from_model.clone(),
                            to: params.selection.model.clone(),
                            source: if session.log.last_run_started().is_some() {
                                cookie_agent_protocol::ExtensionModelSelectSource::User
                            } else {
                                cookie_agent_protocol::ExtensionModelSelectSource::Config
                            },
                        },
                        Some(params.session),
                        Some(&context_id),
                    )
                    .await;
                match result {
                    Ok(result)
                        if result.action
                            == cookie_agent_protocol::ExtensionAllowBlockAction::Block =>
                    {
                        let reason = result
                            .reason
                            .unwrap_or_else(|| format!("model selection blocked by {plugin}"));
                        self.record_plugin_diagnostic(
                            params.session,
                            plugin,
                            PluginDiagnosticKind::HookBlocked,
                            reason.clone(),
                        );
                        return Err(EngineError::ModelSelectionBlocked(reason));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if let Some(failure) = self.hook_failed(
                            params.session,
                            &hooked,
                            ExtensionInterceptionHook::ModelBeforeSelect,
                            error,
                        ) {
                            return Err(EngineError::PluginHookFailed(failure));
                        }
                    }
                }
            }
        }
        // Native tool exposure is needed when composing the provider's prompt
        // sections as well as when publishing its tools later in the run.
        if !acp {
            run_policy.goal_tools_enabled = is_root;
        }
        // The context before the conversation is the previous run's until a
        // refresh point (frozen context spec, section 6).
        let composition = self.context_composition(
            params.session,
            &run_policy,
            params.selection.preset.as_deref(),
            acp,
        )?;
        let agent_md = if let Some(previous) = composition.frozen().filter(|_| is_root && !acp) {
            previous.agent_md.clone()
        } else if is_root && !acp {
            let agent_override = run_policy
                .registry
                .get(&run_policy.agent.agent)
                .and_then(|agent| agent.document.frontmatter.agent_md);
            self.preparing(
                params.session,
                &key,
                RunPreparingStage::ReadingInstructions {},
                self.load_agent_md(
                    params.session,
                    params.selection.preset.as_deref(),
                    agent_override,
                ),
            )
            .await?
        } else {
            Vec::new()
        };
        // A frozen run takes the previous run's system prompt whole, below;
        // what changed in its blocks since is announced instead (stable
        // prefix spec, section 6.3).
        let prompt_blocks_live = composition.frozen().is_none();
        if prompt_blocks_live && !acp {
            self.compose_runtimes_prompt(&mut run_policy, params.session);
            self.compose_attachments_prompt(&mut run_policy, params.session);
            super::prompt_blocks::compose_no_reply_prompt(
                &mut run_policy,
                self.is_delegated_session(params.session),
            );
            self.compose_tool_prompt_sections(&mut run_policy, params.session)?;
            self.compose_skill_listing(params.session, &mut run_policy)?;
        }
        let hooked = if acp {
            AgentPromptHooks::default()
        } else {
            let hooks = self.agent_prompt_hooks(
                params.session,
                &mut run_policy,
                (!producer_start).then(|| params.content.clone()),
            );
            self.preparing(
                params.session,
                &key,
                RunPreparingStage::RunningPlugins {},
                hooks,
            )
            .await?
        };
        let mut prompt_replaced = hooked.replaced;
        let injected_messages = hooked.injected;
        // The previous run's system prompt, byte for byte; a hook's change
        // to it waits for the next refresh point (frozen context spec,
        // section 6.2).
        if let Some(previous) = composition.frozen() {
            run_policy.agent.composed_prompt = previous.composed_prompt.clone();
            run_policy.agent.prompt_fingerprint = previous.prompt_fingerprint.clone();
            run_policy.prompt_blocks = previous.prompt_blocks.clone();
            prompt_replaced = false;
        }
        run_policy.internal_agents = self.freeze_internal_agent_definitions(&run_policy)?;
        // A run that composed a prompt other than the one in force records
        // it before its first request; one that took the previous run's
        // records nothing (`docs/site/specs/session-setup.md` section 5.2).
        if composition.frozen().is_none() {
            let with_blocks = !acp && !prompt_replaced;
            let in_force = self.prompt_in_force_record(params.session)?;
            let unchanged = in_force
                .as_deref()
                .and_then(super::helpers::composed_prompt_of)
                .is_some_and(|(prompt, fingerprint)| {
                    prompt == run_policy.agent.composed_prompt
                        && *fingerprint == run_policy.agent.prompt_fingerprint
                })
                && in_force.as_deref().is_some_and(|record| {
                    matches!(record.payload, Event::SystemPromptComposed { .. })
                        && with_blocks
                            .then(|| {
                                crate::events::prompt_block_texts(
                                    &run_policy.agent.composed_prompt,
                                    &run_policy.prompt_blocks,
                                )
                            })
                            .flatten()
                            == session.log.prompt_blocks().run_blocks
                });
            run_policy.record_prompt = (!unchanged).then_some(with_blocks);
        }
        let run_id = RunId::new_v7();
        let input_through_seq = session.meta.last_event_seq;
        // The run's setup stays in memory; the log records its selection
        // alone (`docs/site/specs/session-setup.md` section 5.1).
        let run_started = Event::RunStarted {
            client_run_id: params.client_run_id.clone(),
            selection: params.selection.clone(),
            agent: None,
            revisions: None,
            internal_agents: Vec::new(),
            input_through_seq,
        };
        // A delegate admission learns its child's run before the run goes
        // live. The parent's cancellation abandons only an admission whose
        // child has no run yet, so once the run is live it is never
        // abandoned (and the child cancelled) for want of an id published
        // later. A cancellation that came first is seen here, before the
        // run exists.
        if let Some((invocation_id, generation)) = admission {
            self.publish_admission_run(invocation_id, generation, params.session, run_id)?;
            if !self.admission_generation_live(invocation_id, generation) {
                self.retract_admission_run(invocation_id, generation, run_id);
                return Err(EngineError::ToolFailed(
                    "delegate admission was abandoned or superseded".into(),
                ));
            }
        }
        let appended = if producer_start {
            let session = params.session;
            self.on_actor_unreconciled(session, move |engine| {
                engine.commit_producer_start(session, run_id, run_started)
            })
            .await
        } else if let Some(seq) = queued_seq {
            // A client can recall the input during setup. Check on the
            // session actor, in the same command that consumes the entry.
            let session = params.session;
            let origin = origin.clone();
            self.on_actor(session, move |engine| {
                let log = engine.inner.store.log(session)?;
                if log.state().queue().get(seq).is_none() {
                    return Err(EngineError::ToolFailed("queued input was recalled".into()));
                }
                engine.append_acknowledged_direct(session, Some(run_id), origin, run_started)
            })
            .await
        } else if admitted.is_some() {
            // A client's start is answered once its input is written, and
            // the run's start is part of that: synced in the background
            // (store locks and durability, decision 10). A delegate's run
            // start stays synced before its parent records it.
            self.append_acknowledged(params.session, Some(run_id), origin.clone(), run_started)
                .await
        } else {
            self.append(params.session, Some(run_id), origin.clone(), run_started)
                .await
        };
        if let Err(error) = appended {
            if let Some((invocation_id, generation)) = admission {
                self.retract_admission_run(invocation_id, generation, run_id);
            }
            return Err(error);
        }
        if let Some(message) = model_notice {
            // The run goes on without it.
            let _ = self
                .append(
                    params.session,
                    Some(run_id),
                    event_origin("engine:model-loop"),
                    Event::Diagnostic {
                        source: cookie_agent_protocol::DiagnosticSource::engine("model-loop")
                            .expect("static diagnostic source is valid"),
                        kind: cookie_agent_protocol::DiagnosticKind::new("model_unavailable")
                            .expect("static diagnostic kind is valid"),
                        message,
                        count: None,
                        detail: None,
                    },
                )
                .await;
        }
        #[cfg(test)]
        if admission.is_some()
            && let Some(hook) = {
                self.inner
                    .test_hooks
                    .delegate_child_run_started_hook
                    .lock()
                    .expect("child run started hook lock")
                    .take()
            }
        {
            if let Some(reached) = hook.reached.lock().expect("reached lock").take() {
                let _ = reached.send(());
            }
            hook.release.notified().await;
        }
        if acp {
            run_policy.goal_tools_enabled = is_root
                && self
                    .inner
                    .store
                    .get(params.session)?
                    .log
                    .state()
                    .goal_open_at_run_start();
        }
        let parent = match session.meta.origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => Some(parent_session_id),
            SessionOrigin::Root => None,
        };
        let active = Arc::new(ActiveRun {
            goal_id: Mutex::new(
                session
                    .log
                    .state()
                    .producers()
                    .goal
                    .as_ref()
                    .map(|goal| goal.goal_id),
            ),
            session: params.session,
            parent,
            policy: Arc::new(run_policy),
            cancellation: CancellationToken::new(),
            cancelled_committed: Mutex::new(false),
            cancelled_by: Mutex::new(None),
            cancel_cause: Mutex::new(None),
            detach_requests: Mutex::new(HashMap::new()),
            started_at: jiff::Timestamp::now(),
            fallback_index: AtomicU64::new(0),
            auto_compaction_failures: AtomicU8::new(0),
            auto_compaction_diagnostic_emitted: AtomicBool::new(false),
        });
        self.inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(run_id, active.clone());
        drop(starting);
        // RunStarted is durable before this entry becomes visible. A shutdown
        // that already swept the active map still owns the end of this run.
        if let Err(error) = self.ensure_not_shutting_down() {
            active.cancel_for_shutdown();
            self.append_run_cancelled_once(&active, run_id, None)?;
            return Err(error);
        }
        // The user's input is recorded at once, before the run's context
        // (AGENTS.md, memory, refresh notices, hook messages): the client
        // shows it from here, and the start is admitted. The model still
        // reads it after that context, where the loop applies it
        // (`docs/site/specs/send-feedback.md`).
        let client_start = admitted.is_some();
        let setup_result = async {
            if producer_start {
                return Ok(());
            }
            if restart_admission {
                let session = params.session;
                self.on_actor_unreconciled(session, move |engine| {
                    engine.promote_producer_inputs_direct(session, run_id, true)?;
                    engine.submit_carried_inputs_direct(session, run_id, carried)
                })
                .await?;
            }
            if let Some(original_content) = original_input {
                self.append_through_actor(
                    params.session,
                    Some(run_id),
                    origin.clone(),
                    Event::UserInputTransformed {
                        original_content,
                        content: params.content.clone(),
                    },
                    client_start,
                )
                .await?;
            }
            self.append_through_actor(
                params.session,
                Some(run_id),
                origin,
                Event::UserInputSubmitted {
                    content: params.content,
                    client_input_id: Some(params.client_run_id),
                },
                client_start,
            )
            .await
        }
        .await;
        if let Err(error) = setup_result {
            return Err(self
                .terminalize_run_setup_failure(&active, run_id, error)
                .await);
        }
        if let Some(admitted) = admitted {
            let _ = admitted.send(run_id);
        }
        #[cfg(test)]
        self.pause_after_run_admitted().await;
        let agent_md_changed = match &composition {
            super::frozen_context::ContextComposition::Refresh { previous, .. } => {
                let turn = |loaded: &[super::agent_md::AttachmentAgentMd]| {
                    loaded
                        .iter()
                        .filter(|loaded| !loaded.entries.is_empty())
                        .map(|loaded| {
                            (
                                loaded.attachment.clone(),
                                loaded.project.clone(),
                                loaded.user,
                                loaded.workspace.clone(),
                                loaded.entries.clone(),
                            )
                        })
                        .collect::<Vec<_>>()
                };
                turn(&agent_md) != turn(&previous.agent_md)
            }
            _ => false,
        };
        for event in agent_md
            .into_iter()
            .flat_map(|loaded| loaded.records(false))
        {
            if let Err(error) = self
                .append(
                    params.session,
                    Some(run_id),
                    event_origin("engine:agent-md"),
                    event,
                )
                .await
            {
                return Err(self
                    .terminalize_run_setup_failure(&active, run_id, error)
                    .await);
            }
        }
        // An ACP agent reads memory only with the context of a session it
        // starts, which takes its snapshot then.
        // A frozen run keeps the turns before the conversation; what a client
        // attached since the previous run joins where the model reads it.
        if composition.frozen().is_some()
            && let Err(error) = self
                .add_attached_context(
                    params.session,
                    run_id,
                    params.selection.preset.as_deref(),
                    is_root
                        && !acp
                        && run_policy_agent_md(&active.policy, &self.inner.config.load().runtime),
                )
                .await
        {
            return Err(self
                .terminalize_run_setup_failure(&active, run_id, error)
                .await);
        }
        let memory_mode = match &composition {
            super::frozen_context::ContextComposition::Live => {
                super::memory::runs::SnapshotMode::Composed
            }
            super::frozen_context::ContextComposition::Refresh { .. } => {
                super::memory::runs::SnapshotMode::Refresh
            }
            super::frozen_context::ContextComposition::Frozen(_) => {
                super::memory::runs::SnapshotMode::Frozen
            }
        };
        let memory_changed = if acp {
            false
        } else {
            match self
                .refresh_memory_snapshot(params.session, run_id, &active.policy, memory_mode)
                .await
            {
                Ok(changed) => changed,
                Err(error) => {
                    return Err(self
                        .terminalize_run_setup_failure(&active, run_id, error)
                        .await);
                }
            }
        };
        if let super::frozen_context::ContextComposition::Refresh {
            reason,
            drift,
            previous,
        } = composition
            && let Err(error) = self
                .record_refresh(
                    params.session,
                    run_id,
                    super::frozen_context::Refresh {
                        reason,
                        drift,
                        previous,
                        agent_md: agent_md_changed,
                        memory: memory_changed,
                    },
                    &active.policy,
                )
                .await
        {
            return Err(self
                .terminalize_run_setup_failure(&active, run_id, error)
                .await);
        }
        for message in injected_messages {
            if let Err(error) = self
                .append(
                    params.session,
                    Some(run_id),
                    event_origin("engine:model-loop"),
                    Event::MessageInjected {
                        role: message.role,
                        content: message.content.into(),
                    },
                )
                .await
            {
                return Err(self
                    .terminalize_run_setup_failure(&active, run_id, error)
                    .await);
            }
        }
        self.clear_skill_turn_state(params.session);
        if staged_skill.is_some()
            && let Some(plan) = self.take_pending_child_skill(params.session)
            && let Err(error) = self
                .install_prepared_skill(params.session, Some(run_id), &plan)
                .await
        {
            return Err(self
                .terminalize_run_setup_failure(&active, run_id, error)
                .await);
        }
        // A sweeper, or a stop, may have terminalized this durable run before
        // its loop started. Never resurrect a stopped run with a live loop,
        // but tell an ACP agent: its own work may be running.
        if self.run_stop_recorded(params.session, run_id)? {
            self.inner
                .sessions
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&run_id);
            if active.policy.acp_agent().is_some() {
                self.cancel_live_acp_session(params.session).await;
            }
            return Ok(RunStartResult { run_id });
        }
        let engine = self.clone();
        let session_id = params.session;
        // Held until the task has started the session's queued input, so a
        // waiting restart does not fall between this run and the next.
        let restart_hold = self.hold_restart();
        let task = tokio::spawn(async move {
            let _restart_hold = restart_hold;
            let _slot = super::messaging::mailbox::RunTaskSlot {
                engine: engine.clone(),
                run_id,
            };
            if let Some((name, args)) = direct_skill
                && let Err(error) = engine
                    .execute_direct_skill(active.clone(), run_id, name, args)
                    .await
            {
                let failure = engine.run_failure_event(active.session, run_id, &error);
                if matches!(error, EngineError::Permission(_)) {
                    tokio::select! {
                        () = active.cancellation.cancelled() => {
                            let _ = engine.append_run_cancelled_once(&active, run_id, None);
                        }
                        () = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                            let _ = engine.append_run_end(active.session, run_id, failure).await;
                        }
                    }
                } else if active.cancellation.is_cancelled() {
                    let _ = engine.append_run_cancelled_once(&active, run_id, None);
                } else {
                    let _ = engine.append_run_end(active.session, run_id, failure).await;
                }
                if let Ok(mut active_runs) = engine.inner.sessions.active.lock() {
                    active_runs.remove(&run_id);
                }
                let _ = engine.reconcile_producers(session_id).await;
                return;
            }
            let ended = if active.policy.acp_agent().is_some() {
                engine.run_acp_loop(run_id, active.clone()).await
            } else {
                engine.run_loop(run_id, active.clone()).await
            };
            if let Err(error) = ended {
                // A provider-attempt persistence error may also prevent the
                // terminal append. Retain this active tombstone for reopen
                // reconciliation rather than clearing a durably Running run.
                // A cancelled run writes its terminal event straight to the
                // log. Shutdown cancels every active run and closes the session
                // mailboxes to new traffic in the same breath, so routing this
                // append through the actor would drop exactly the
                // terminal event that shutdown just asked for and leave the run
                // to be repaired as a restart interruption instead.
                let terminalized = if active.cancellation.is_cancelled() {
                    engine
                        .append_run_cancelled_once(&active, run_id, Some(error.user_message()))
                        .map(|_| ())
                } else {
                    engine
                        .append_run_end(
                            session_id,
                            run_id,
                            engine.run_failure_event(session_id, run_id, &error),
                        )
                        .await
                };
                if let Err(terminal_error) = terminalized {
                    eprintln!(
                        "run {run_id} terminalization failed: {}",
                        terminal_error.user_message()
                    );
                    return;
                }
            }
            // The terminal append released the entry already, unless the run
            // was ended from outside (`cancel_run_durably`), which leaves it
            // for this task to drop once it has wound down.
            if let Ok(mut active_runs) = engine.inner.sessions.active.lock() {
                active_runs.remove(&run_id);
            }
            let _ = engine.reconcile_producers(session_id).await;
            engine.drain_queued_input(session_id).await;
            // The delegation monitor can observe a terminal event appended
            // from outside before this task releases its active-run pin.
            // Retry eviction now so a skipped completion sweep need not wait
            // for the periodic janitor.
            if let Err(error) = engine.evict_idle_subagents().await {
                eprintln!("session {session_id} completion eviction failed: {error}");
            }
        });
        self.register_run_task(run_id, task);
        Ok(RunStartResult { run_id })
    }

    pub(super) async fn intercept_user_input(
        &self,
        session_id: SessionId,
        content: cookie_agent_protocol::UserContent,
    ) -> Result<UserInputInterception, EngineError> {
        let session = self.inner.store.get(session_id)?;
        if !matches!(session.meta.origin, SessionOrigin::Root) {
            return Ok(UserInputInterception::Accepted {
                content,
                original: None,
            });
        }
        self.inner.plugins.await_eager_ready().await;
        let mut current = content.clone();
        let context_id = crate::plugin::plugin_context_id();
        for hooked in self
            .inner
            .plugins
            .interception_plugins(ExtensionInterceptionHook::UserBeforeInput)
        {
            let plugin = hooked.name.clone();
            let result = self
                .inner
                .plugins
                .intercept_named::<_, cookie_agent_protocol::ExtensionUserBeforeInputResult>(
                    &plugin,
                    cookie_agent_protocol::PLUGIN_INTERCEPT_USER_BEFORE_INPUT_METHOD,
                    &ExtensionUserBeforeInputParams {
                        session_id,
                        context_id: context_id.clone(),
                        content: current.clone(),
                    },
                    Some(session_id),
                    Some(&context_id),
                )
                .await;
            match result {
                Ok(result) if result.action == ExtensionUserBeforeInputAction::Transform => {
                    let transformed = result
                        .content
                        .ok_or_else(|| "plugin transformed user input without content".to_owned())
                        .and_then(|content| {
                            crate::plugin::hook_views::transformed_input(&current, content)
                        });
                    match transformed {
                        Ok(content) => current = content,
                        Err(message) => self.record_plugin_diagnostic(
                            session_id,
                            plugin,
                            PluginDiagnosticKind::InvalidModification,
                            message,
                        ),
                    }
                }
                Ok(result) if result.action == ExtensionUserBeforeInputAction::Handled => {
                    return Ok(UserInputInterception::Handled {
                        reason: result
                            .reason
                            .unwrap_or_else(|| format!("handled by {plugin}")),
                    });
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(failure) = self.hook_failed(
                        session_id,
                        &hooked,
                        ExtensionInterceptionHook::UserBeforeInput,
                        error,
                    ) {
                        return Err(EngineError::PluginHookFailed(failure));
                    }
                }
            }
        }
        // A transform cannot add files, so the result names only files the
        // input already named.
        let original = (current != content).then_some(content);
        Ok(UserInputInterception::Accepted {
            content: current,
            original,
        })
    }

    async fn terminalize_run_setup_failure(
        &self,
        active: &Arc<ActiveRun>,
        run_id: RunId,
        setup_error: EngineError,
    ) -> EngineError {
        if active.cancellation.is_cancelled() {
            // A stop during setup reaches an ACP agent as one before the
            // run's loop does: its own work may be running.
            if active.policy.acp_agent().is_some() {
                self.cancel_live_acp_session(active.session).await;
            }
            return self
                .append_run_cancelled_once(active, run_id, None)
                .err()
                .unwrap_or(setup_error);
        }
        match self
            .append_run_end(
                active.session,
                run_id,
                self.run_failure_event(active.session, run_id, &setup_error),
            )
            .await
        {
            Ok(()) => setup_error,
            Err(terminal_error) => terminal_error,
        }
    }

    fn run_failure_event(&self, session: SessionId, run: RunId, error: &EngineError) -> Event {
        let model_error = match error {
            EngineError::Model(error) => Some(model_error_summary(error)),
            _ => None,
        };
        let resolved_model = model_error.as_ref().and_then(|_| {
            self.inner
                .store
                .get(session)
                .ok()?
                .log
                .state()
                .last_attempt_model(run)
                .cloned()
        });
        Event::run_finished(cookie_agent_protocol::RunOutcome::Failed {
            error: safe_error(&cookie_agent_protocol::diagnostics::error_chain(error)),
            model_error,
            resolved_model,
        })
    }

    /// Records the prompt `active`'s admission composed, once, before the
    /// run's first request (`docs/site/specs/session-setup.md` section 5.2).
    /// A stop that ended the run first refuses the record; the run goes on
    /// to its own cancellation, which still tells an ACP agent of the stop.
    pub(super) async fn record_composed_prompt(
        &self,
        run_id: RunId,
        active: &ActiveRun,
    ) -> Result<(), EngineError> {
        let Some(with_blocks) = active.policy.record_prompt else {
            return Ok(());
        };
        if self
            .inner
            .store
            .get(active.session)?
            .log
            .state()
            .run_prompt(run_id)
            .is_some()
        {
            return Ok(());
        }
        self.append(
            active.session,
            Some(run_id),
            event_origin("engine:prompt"),
            Event::SystemPromptComposed {
                composed_prompt: active.policy.agent.composed_prompt.clone(),
                prompt_fingerprint: active.policy.agent.prompt_fingerprint.clone(),
                blocks: with_blocks.then(|| active.policy.prompt_blocks.clone()),
            },
        )
        .await
        .or_else(|error| {
            if active.cancellation.is_cancelled() {
                Ok(())
            } else {
                Err(error)
            }
        })
    }

    pub(super) async fn run_loop(
        &self,
        run_id: RunId,
        active: Arc<ActiveRun>,
    ) -> Result<(), EngineError> {
        let _artifact_handoff = self.inner.artifacts.hold(active.session).await;
        self.record_composed_prompt(run_id, &active).await?;
        // Sticky chain position belongs to this run, not one agent-loop pass.
        let mut fallback_entry = 0_usize;
        let mut replay_audit = ReplayWarningAudit::default();
        loop {
            if active.cancellation.is_cancelled() {
                self.append_run_cancelled_once(&active, run_id, None)?;
                return Ok(());
            }
            let override_model = self.take_skill_model_override(active.session);
            let mut turn_policy = None;
            if let Some(model) = override_model {
                let descriptor = active
                    .policy
                    .runtime
                    .result
                    .snapshot
                    .models
                    .iter()
                    .find(|descriptor| descriptor.key == model)
                    .ok_or(EngineError::NoRunnableModel)?;
                let selection = cookie_agent_protocol::ModelSelection {
                    model,
                    variant: descriptor.default_variant.clone(),
                };
                let binding = crate::model_snapshots::binding_for_selection(
                    &active.policy.runtime.current_manifest,
                    &active.policy.runtime.models,
                    &selection,
                )?;
                let mut policy = active.policy.as_ref().clone();
                policy.selected_suffix = vec![binding];
                turn_policy = Some(policy);
                fallback_entry = 0;
            }
            let policy = turn_policy.as_ref().unwrap_or(&active.policy);
            self.reconnect_loaded_mcp(active.session).await;
            let mut published_tools = self.published_tool_definitions(active.session, policy)?;
            // A round start and an announcement land before the request, so
            // the history the request is built from holds them.
            for payload in std::mem::take(&mut published_tools.pending) {
                self.append(
                    active.session,
                    Some(run_id),
                    event_origin("engine:deferred-tools"),
                    payload,
                )
                .await?;
            }
            // The system prompt's blocks stay as the round froze them; what
            // changed since is told in place (stable prefix spec, section
            // 6.3). A block that cannot be composed now is not announced.
            // The blocks are composed from the tools just published when
            // they were published for this policy.
            let composition = turn_policy
                .is_none()
                .then_some(&published_tools.composition);
            if let Ok(Some(announcement)) =
                self.prompt_blocks_announcement(active.session, &active.policy, composition)
            {
                self.append(
                    active.session,
                    Some(run_id),
                    event_origin("engine:prompt"),
                    announcement,
                )
                .await?;
            }
            // Attachments that failed since the last request: told now, after
            // the round's tool results, as user history.
            if let Some(note) = self.take_attachment_notes(active.session) {
                self.record_attachment_notes(active.session, Some(run_id), &note)
                    .await?;
            }
            let prompt_events = self.prompt_events(active.session, run_id).await?;
            let attempt = match self
                .stream_attempt(
                    &active,
                    run_id,
                    policy,
                    &mut fallback_entry,
                    &mut replay_audit,
                    prompt_events,
                    std::mem::take(&mut published_tools.definitions),
                )
                .await
            {
                Ok(mut events) => {
                    if let Some(republished) = events.republished.take() {
                        published_tools = *republished;
                    }
                    events
                }
                Err(error) => {
                    if active.cancellation.is_cancelled() {
                        self.append_run_cancelled_once(&active, run_id, None)?;
                        return Ok(());
                    }
                    self.append_run_end(
                        active.session,
                        run_id,
                        self.run_failure_event(active.session, run_id, &error),
                    )
                    .await?;
                    return Ok(());
                }
            };
            let final_text = attempt
                .turn
                .content
                .iter()
                .filter_map(|part| match part {
                    PersistedAssistantPart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>();
            if matches!(
                attempt.turn.finish_reason,
                cookie_agent_protocol::ModelFinishReason::Cancelled
                    | cookie_agent_protocol::ModelFinishReason::Aborted
            ) {
                // An aborted turn is the salvage of a cancellation whose
                // cause is already recorded; a cancelled one is the
                // provider's own ending.
                active.record_cancel_cause(super::CancelCause::Reason(
                    "the model provider cancelled its response".into(),
                ));
                active.cancellation.cancel();
            }
            let in_stream_results = attempt
                .turn
                .content
                .iter()
                .filter_map(|part| match part {
                    PersistedAssistantPart::ToolResult { tool_call_id, .. } => {
                        Some(tool_call_id.as_str())
                    }
                    _ => None,
                })
                .collect::<HashSet<_>>();
            let approvals = attempt
                .turn
                .content
                .iter()
                .filter_map(|part| match part {
                    PersistedAssistantPart::ToolApproval {
                        tool_call_id,
                        message,
                        ..
                    } => Some((tool_call_id.as_str(), message.clone())),
                    _ => None,
                })
                .collect::<HashMap<_, _>>();
            let mut calls = attempt
                .turn
                .content
                .iter()
                .enumerate()
                .filter_map(|(content_index, part)| match part {
                    PersistedAssistantPart::ToolCall {
                        id,
                        provider_item_id,
                        name,
                        input,
                        ..
                    } if !in_stream_results.contains(id.as_str()) => Some((
                        ToolCallId::new_v7(),
                        content_index as u32,
                        id.clone(),
                        provider_item_id.clone(),
                        name.clone(),
                        input.clone(),
                        approvals.get(id.as_str()).cloned().flatten(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>();
            // A `tool_call` runs the tool it names in its place: everything
            // from here sees that tool. The turn above records the call as
            // the model made it.
            let mut unresolved_calls = HashMap::new();
            if published_tools.mode == DeferralMode::Call {
                for call in calls.iter_mut().filter(|call| call.4.as_str() == TOOL_CALL) {
                    match super::tool_execution::unwrap_tool_call(&published_tools, &call.5) {
                        Ok((name, arguments)) => match SafeCode::new(name.clone()) {
                            Ok(name) => {
                                call.4 = name;
                                call.5 = arguments;
                            }
                            Err(_) => {
                                unresolved_calls
                                    .insert(call.0, format!("`{name}` cannot be called"));
                            }
                        },
                        Err(message) => {
                            unresolved_calls.insert(call.0, message);
                        }
                    }
                }
            }
            if active.cancellation.is_cancelled() {
                self.append_run_cancelled_once(&active, run_id, None)?;
                return Ok(());
            }
            if calls.is_empty() {
                let promoted = self
                    .request(active.session, |reply| {
                        SessionCommand::PromotePendingOrComplete {
                            run: run_id,
                            final_text: (!final_text.is_empty()).then_some(final_text.clone()),
                            complete_if_empty: true,
                            reply,
                        }
                    })
                    .await?;
                if promoted {
                    continue;
                }
                return Ok(());
            }
            if calls.len() > MAX_PENDING_PREPARED_TOOLS {
                return Err(ModelError::invalid_response(format!(
                    "model requested {} prepared tools; the limit is {MAX_PENDING_PREPARED_TOOLS}",
                    calls.len()
                ))
                .into());
            }
            let mut prepared = Vec::new();
            // A routed tool's call goes to the machine its `machine` names,
            // else the round's default (machines on demand, section 5.1).
            let mut routing_failures = unresolved_calls;
            let batch_calls = calls
                .iter()
                .map(|(id, _, _, _, tool, arguments, _)| {
                    let mut arguments = arguments.clone();
                    let published = match published_tools.tools.get(tool.as_str()) {
                        Some(published) => match published.route(tool.as_str(), &mut arguments) {
                            Ok(route) => Some(route),
                            Err(message) => {
                                routing_failures.insert(*id, message);
                                Some(published)
                            }
                        },
                        None => None,
                    };
                    (
                        ToolCall {
                            id: *id,
                            name: tool.to_string(),
                            arguments,
                        },
                        published,
                    )
                })
                .collect();
            let scoped_instructions = self.scoped_agent_md_enabled(&active)?
                && attempt.turn_context.model.provider_id().as_str()
                    != cookie_agent_protocol::ACP_MODEL_PROVIDER;
            let batch_prepared = self
                .prepare_published_tool_calls(
                    active.session,
                    run_id,
                    batch_calls,
                    &active.policy,
                    Arc::clone(&attempt.turn_context),
                    scoped_instructions,
                )
                .await;
            let mut batch_prepared = batch_prepared.into_iter();
            // Every start is written first and one sync covers them all
            // before any tool runs (store locks and durability, section 4.1).
            let mut started = Vec::with_capacity(calls.len());
            for (id, content_index, model_call_id, provider_item_id, tool, _arguments, approval) in
                calls.iter()
            {
                let output_declaration = published_tools
                    .tools
                    .get(tool.as_str())
                    .map(|tool| tool.spec.output.clone())
                    .unwrap_or_default();
                self.inner
                    .output
                    .hubs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .entry(*id)
                    .or_insert_with(|| OutputHub::new(*id, 64 * 1024))
                    .declare(&output_declaration);
                let mut prepared_call = batch_prepared.next().expect("batch preparation count");
                if let Some(message) = routing_failures.remove(id) {
                    prepared_call.prepared = Err(ToolFailure {
                        partial_output: None,
                        code: ToolCallFailureCode::ExecutionFailed,
                        message,
                    });
                } else if published_tools.departed.contains(tool.as_str()) {
                    // Still declared until the round ends (deferred tools in
                    // cookie, section 8.2), but nothing serves it.
                    prepared_call.prepared = Err(ToolFailure {
                        partial_output: None,
                        code: ToolCallFailureCode::ExecutionFailed,
                        message: self.departed_tool_message(
                            active.session,
                            tool.as_str(),
                            &published_tools,
                        ),
                    });
                } else if !published_tools.tools.contains_key(tool.as_str()) {
                    // The request never declared it: say why, and what
                    // would let a call through.
                    prepared_call.prepared = Err(ToolFailure {
                        partial_output: None,
                        code: ToolCallFailureCode::ExecutionFailed,
                        message: self.unpublished_tool_message(
                            active.session,
                            &active.policy,
                            tool.as_str(),
                            &published_tools,
                        ),
                    });
                } else if published_tools.unloaded.contains(tool.as_str()) {
                    // As the announcement says: a deferred tool is called
                    // only once a result loaded it.
                    prepared_call.prepared = Err(ToolFailure {
                        partial_output: None,
                        code: ToolCallFailureCode::ExecutionFailed,
                        message: format!(
                            "`{tool}` is not loaded: load it with `tool_search` (query \"select:{tool}\") before calling it"
                        ),
                    });
                }
                if attempt
                    .normalized_tool_calls
                    .contains(model_call_id.as_str())
                {
                    // Refuse the alias rather than executing a tool whose
                    // published name coincidentally matches the coerced name.
                    prepared_call.prepared = Err(ToolFailure {
                        partial_output: None,
                        code: ToolCallFailureCode::ExecutionFailed,
                        message: "tool call name was normalized from invalid provider output"
                            .to_owned(),
                    });
                }
                let operation_fingerprint = prepared_call.prepared.as_ref().map_or_else(
                    |_| {
                        fallback_operation_fingerprint(
                            &prepared_call.call,
                            prepared_call.permission_name.as_deref(),
                        )
                    },
                    |prepared| OperationFingerprint::from_prepared_operation(prepared.operation()),
                );
                let start = self
                    .append_deferring_sync(
                        active.session,
                        Some(run_id),
                        event_origin("engine:model-loop"),
                        Event::ToolCallStarted {
                            start: ToolCallStart {
                                tool_call_id: *id,
                                output: output_declaration,
                                owner: cookie_agent_protocol::AssistantToolCallRef {
                                    model_turn_seq: attempt.model_turn_seq,
                                    content_index: *content_index,
                                    model_call_id: model_call_id.clone(),
                                    provider_item_id: provider_item_id.clone(),
                                },
                                presentation: prepared_call.presentation.clone(),
                                operation_fingerprint,
                                background: prepared_call.background.is_some(),
                            },
                        },
                    )
                    .await;
                match start {
                    Ok(start) => started.push(start),
                    Err(error) => {
                        // What was written still syncs and publishes.
                        let _ = self.sync_appended(active.session, &started);
                        return Err(error);
                    }
                }
                prepared.push((prepared_call, approval.clone()));
            }
            self.sync_appended(active.session, &started)?;
            let mut tasks = Vec::new();
            for (prepared, approval) in prepared {
                if prepared.prepared.is_err() {
                    let Err(error) = prepared.prepared else {
                        unreachable!()
                    };
                    tasks.push((PendingTool::ImmediateFailure(error), approval));
                    continue;
                }
                let task = match self.decide_tool_permission(&active, &prepared) {
                    Ok(permission) => PendingTool::Prepared {
                        prepared: Box::new(prepared),
                        permission,
                    },
                    Err(error) => PendingTool::ImmediateFailure(error),
                };
                tasks.push((task, approval));
            }

            // Resolve every interactive decision before dispatching any call. This keeps
            // approval prompts serialized in model order and prevents auto-approved siblings
            // from starting while an Ask sibling is pending.
            let mut approved_tasks = Vec::with_capacity(tasks.len());
            for (task, approval) in tasks {
                let PendingTool::Prepared {
                    prepared,
                    permission,
                } = task
                else {
                    approved_tasks.push(task);
                    continue;
                };
                if active.cancellation.is_cancelled() {
                    approved_tasks.push(PendingTool::Prepared {
                        prepared,
                        permission,
                    });
                    continue;
                }
                if let Some(message) = approval
                    && permission.effect != cookie_agent_protocol::PermissionEffect::Deny
                {
                    let outcome = self
                        .request_model_approval(
                            &active,
                            run_id,
                            ModelApprovalInput {
                                operation: prepared
                                    .prepared
                                    .as_ref()
                                    .expect("prepared operation")
                                    .operation(),
                                policy_labels: prepared
                                    .prepared
                                    .as_ref()
                                    .expect("prepared operation")
                                    .policy_labels(),
                                executor: prepared
                                    .prepared
                                    .as_ref()
                                    .expect("prepared operation")
                                    .executor()
                                    .clone(),
                                message: Some(message),
                                tool: ApprovalToolInput {
                                    tool_call_id: prepared.call.id,
                                    origin: prepared.origin(),
                                    allow_reviewer_rule: prepared.has_approval_rule_scope(),
                                },
                            },
                        )
                        .await;
                    match outcome {
                        Ok(outcome) if outcome.approved => {}
                        Ok(outcome) => {
                            approved_tasks
                                .push(PendingTool::ImmediateFailure(outcome.denial("model")));
                            continue;
                        }
                        Err(error) => {
                            approved_tasks.push(PendingTool::ImmediateFailure(ToolFailure {
                                partial_output: None,
                                code: ToolCallFailureCode::ExecutionFailed,
                                message: error.to_string(),
                            }));
                            continue;
                        }
                    }
                }
                match self
                    .resolve_tool_permission(&active, run_id, &prepared, &permission)
                    .await
                {
                    Ok(()) => approved_tasks.push(PendingTool::Prepared {
                        prepared,
                        permission,
                    }),
                    Err(error) => approved_tasks.push(PendingTool::ImmediateFailure(error)),
                }
            }

            let scoped = if scoped_instructions {
                self.preflight_scoped_agent_md(
                    &active,
                    &attempt.scoped_visibility,
                    &mut approved_tasks,
                )
                .await?
            } else {
                super::scoped_agent_md::ScopedBatch::default()
            };

            let mut parallel = tokio::task::JoinSet::new();
            let mut exclusive = Vec::new();
            // Parallel calls sharing a serialization key (chained same-target
            // preparations) execute sequentially in model call order inside
            // one task; distinct keys stay parallel across tasks.
            let mut keyed: Vec<(crate::PreparedSerializationKey, Vec<_>)> = Vec::new();
            for (call, task) in calls.into_iter().zip(approved_tasks) {
                let concurrency = match &task {
                    PendingTool::Prepared { prepared, .. } => prepared.concurrency(),
                    PendingTool::ImmediateFailure(_) => ToolConcurrency::Parallel,
                };
                let key = match &task {
                    PendingTool::Prepared { prepared, .. } => prepared.serialization_key(),
                    PendingTool::ImmediateFailure(_) => None,
                };
                let execution = (
                    call.0,
                    call.4,
                    call.5,
                    task,
                    Arc::clone(&attempt.turn_context),
                );
                match (concurrency, key) {
                    (ToolConcurrency::Parallel, Some(key)) => {
                        if let Some((_, group)) =
                            keyed.iter_mut().find(|(candidate, _)| *candidate == key)
                        {
                            group.push(execution);
                        } else {
                            keyed.push((key, vec![execution]));
                        }
                    }
                    (ToolConcurrency::Parallel, None) => {
                        let engine = self.clone();
                        let active = active.clone();
                        parallel.spawn(async move {
                            engine
                                .execute_and_commit_tool(
                                    active,
                                    run_id,
                                    execution.0,
                                    execution.1,
                                    execution.2,
                                    execution.3,
                                    execution.4,
                                    scoped_instructions,
                                )
                                .await
                        });
                    }
                    (_, _) => exclusive.push(execution),
                }
            }
            for (_, group) in keyed {
                let engine = self.clone();
                let active = active.clone();
                parallel.spawn(async move {
                    let mut group_error = None;
                    for execution in group {
                        let result = engine
                            .execute_and_commit_tool(
                                active.clone(),
                                run_id,
                                execution.0,
                                execution.1,
                                execution.2,
                                execution.3,
                                execution.4,
                                scoped_instructions,
                            )
                            .await;
                        if let Err(error) = result
                            && group_error.is_none()
                        {
                            group_error = Some(error);
                        }
                    }
                    group_error.map_or(Ok(()), Err)
                });
            }

            let mut dispatch_error = None;
            while let Some(joined) = parallel.join_next().await {
                let result = joined.unwrap_or(Err(EngineError::ActorStopped));
                if let Err(error) = result
                    && dispatch_error.is_none()
                {
                    dispatch_error = Some(error);
                }
            }
            for (id, tool, arguments, task, turn_context) in exclusive {
                let result = self
                    .execute_and_commit_tool(
                        active.clone(),
                        run_id,
                        id,
                        tool,
                        arguments,
                        task,
                        turn_context,
                        scoped_instructions,
                    )
                    .await;
                if let Err(error) = result
                    && dispatch_error.is_none()
                {
                    dispatch_error = Some(error);
                }
            }
            if let Some(error) = dispatch_error {
                return Err(error);
            }
            if !active.cancellation.is_cancelled() {
                let mut appended = Vec::with_capacity(scoped.deliveries.len());
                for (id, delivery) in scoped.deliveries {
                    match self
                        .append_deferring_sync(
                            active.session,
                            Some(run_id),
                            event_origin("engine:agent-md"),
                            Event::ScopedAgentMdLoaded {
                                after_tool: id,
                                delivery: Box::new(delivery),
                            },
                        )
                        .await
                    {
                        Ok(record) => appended.push(record),
                        Err(error) => {
                            let _ = self.sync_appended(active.session, &appended);
                            return Err(error);
                        }
                    }
                }
                if !appended.is_empty() {
                    self.sync_appended(active.session, &appended)?;
                }
                for (attachment, skip) in scoped.skipped {
                    self.append(
                        active.session,
                        Some(run_id),
                        event_origin("engine:agent-md"),
                        Event::agent_md_skipped(&skip, &attachment),
                    )
                    .await?;
                }
                if scoped.unresolved {
                    self.append(
                        active.session,
                        Some(run_id),
                        event_origin("engine:agent-md"),
                        Event::Diagnostic {
                            source: cookie_agent_protocol::DiagnosticSource::engine("agent-md")
                                .expect("static source"),
                            kind: cookie_agent_protocol::DiagnosticKind::new("agent_md_unreadable")
                                .expect("static kind"),
                            message: "Could not finish reading scoped AGENTS.md instructions."
                                .into(),
                            count: None,
                            detail: None,
                        },
                    )
                    .await?;
                }
            }
            if active.cancellation.is_cancelled() {
                self.append_run_cancelled_once(&active, run_id, None)?;
                return Ok(());
            }
            self.request(active.session, |reply| {
                SessionCommand::PromotePendingOrComplete {
                    run: run_id,
                    final_text: None,
                    complete_if_empty: false,
                    reply,
                }
            })
            .await?;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_and_commit_tool(
        &self,
        active: Arc<ActiveRun>,
        run: RunId,
        id: ToolCallId,
        tool: cookie_agent_protocol::SafeCode,
        original_arguments: serde_json::Value,
        task: PendingTool,
        turn_context: Arc<TurnAgentContext>,
        scoped_instructions: bool,
    ) -> Result<(), EngineError> {
        let _publication = ToolOutputPublication {
            engine: self.clone(),
            call_id: id,
        };
        let mut hook_origin = None;
        let (mut result, arguments) = if active.cancellation.is_cancelled() {
            (
                Err(ToolFailure {
                    partial_output: None,
                    code: ToolCallFailureCode::ExecutionFailed,
                    message: super::tool_execution::interrupted_message(
                        active.cancel_cause().as_ref(),
                        false,
                    ),
                }),
                original_arguments,
            )
        } else {
            match task {
                PendingTool::Prepared { prepared, .. } => {
                    hook_origin = prepared.hook_origin();
                    let intercepted_arguments = prepared.intercepted_arguments.clone();
                    let result = self
                        .execute_approved_tool(
                            active.clone(),
                            run,
                            *prepared,
                            turn_context,
                            true,
                            scoped_instructions,
                        )
                        .await;
                    let arguments = intercepted_arguments
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    (result, arguments)
                }
                PendingTool::ImmediateFailure(failure) => (Err(failure), original_arguments),
            }
        };
        let cancelled = active.cancellation.is_cancelled();
        let after_result_plugins = self
            .inner
            .plugins
            .interception_plugins(ExtensionInterceptionHook::ToolAfterResult);
        let (mut result_content, is_error) = if after_result_plugins.is_empty() {
            (String::new(), false)
        } else {
            match &result {
                Ok(result) => (result.output.clone(), cancelled),
                Err(failure) => (failure.message.clone(), true),
            }
        };
        let context_id = crate::plugin::plugin_context_id();
        for hooked in after_result_plugins {
            let plugin = hooked.name.clone();
            let intercepted = self
                .inner
                .plugins
                .intercept_named::<_, cookie_agent_protocol::ExtensionToolAfterResultResult>(
                    &plugin,
                    cookie_agent_protocol::PLUGIN_INTERCEPT_TOOL_AFTER_RESULT_METHOD,
                    &ExtensionToolAfterResultParams {
                        session_id: active.session,
                        context_id: context_id.clone(),
                        tool: tool.to_string(),
                        origin: hook_origin.clone().map(Into::into),
                        arguments: arguments.clone(),
                        result_content: result_content.clone(),
                        is_error,
                    },
                    Some(active.session),
                    Some(&context_id),
                )
                .await;
            match intercepted {
                Ok(intercepted)
                    if intercepted.action == ExtensionToolAfterResultAction::Replace =>
                {
                    if let Some(replacement) = intercepted.replacement_content {
                        if replacement.len() > active.policy.result_limits.tool_output.max_bytes {
                            self.record_plugin_diagnostic(
                                active.session,
                                plugin,
                                PluginDiagnosticKind::InvalidModification,
                                "plugin replacement exceeds the tool output byte limit".into(),
                            );
                            continue;
                        }
                        result_content.clone_from(&replacement);
                        match &mut result {
                            Ok(result) => result.output = replacement,
                            Err(failure) => failure.message = replacement,
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(failure) = self.hook_failed(
                        active.session,
                        &hooked,
                        ExtensionInterceptionHook::ToolAfterResult,
                        error,
                    ) {
                        // The tool ran, but its result reaches the model only
                        // through a hook that could not check it.
                        result = Err(ToolFailure {
                            partial_output: None,
                            code: ToolCallFailureCode::ExecutionFailed,
                            message: format!("Tool result withheld: {failure}."),
                        });
                        break;
                    }
                }
            }
        }
        if let Ok(result) = &mut result
            && !cancelled
            && self.inner.config.load().runtime.loop_warning.enabled
            && let Some(warning) = super::loop_guard::loop_warning(
                self.inner
                    .store
                    .log(active.session)?
                    .state()
                    .loop_calls(run)
                    .unwrap_or(&std::collections::VecDeque::new()),
                id,
                &result.output,
            )
            && result.output.len() + warning.len()
                <= cookie_agent_protocol::PersistedToolResult::MAX_OUTPUT_BYTES
        {
            result.output.push_str(&warning);
        }
        self.submit_tool_result_status(active.session, run, id, result, cancelled, None)
            .await?;
        Ok(())
    }

    /// Records the names of the tools about to be sent so clients can show
    /// them, skipping the record when the session's latest one already
    /// matches. A deferred tool no result loaded yet is searchable, on a
    /// model that loads deferred tools; elsewhere oven sends it up front.
    async fn record_model_tools(
        &self,
        session: SessionId,
        run: RunId,
        attempt_id: cookie_agent_protocol::AttemptId,
        request: &ModelRequest,
        binding: &cookie_agent_protocol::FrozenModelBinding,
    ) -> Result<(), EngineError> {
        let mut tool_names = request
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<Vec<_>>();
        // Where nothing loads, the deferred tools are not in the request:
        // they are the ones `tool_search` finds.
        let view = self.deferral_view(session);
        let deferred_tool_names = if view.via_call {
            let deferred = view
                .deferred
                .iter()
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>();
            tool_names.extend(deferred.iter().cloned());
            deferred
        } else if cookie_agent_models::DeferredToolsSupport::of_descriptor(&binding.descriptor)
            .defers()
        {
            let plan = oven_sdk::DeferredTools::of(request);
            request
                .tools
                .iter()
                .filter(|tool| tool.is_deferred() && !plan.is_loaded(&tool.name))
                .map(|tool| tool.name.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.record_model_tool_names(session, run, attempt_id, tool_names, deferred_tool_names)
            .await
    }

    /// Records `tool_names` as the tools of `attempt_id`, skipping the
    /// record when the session's latest one already matches: a model
    /// run's request tools, or the tools cookie offers an ACP agent over
    /// its MCP bridge.
    pub(super) async fn record_model_tool_names(
        &self,
        session: SessionId,
        run: RunId,
        attempt_id: cookie_agent_protocol::AttemptId,
        tool_names: Vec<String>,
        deferred_tool_names: Vec<String>,
    ) -> Result<(), EngineError> {
        // Names a record cannot carry are still sent; clients keep showing
        // the previous record.
        if !cookie_agent_protocol::valid_model_tool_names(&tool_names)
            || !cookie_agent_protocol::valid_model_tool_names(&deferred_tool_names)
            || self
                .inner
                .store
                .get(session)?
                .log
                .last_model_tools_match(&tool_names, &deferred_tool_names)
        {
            return Ok(());
        }
        self.append(
            session,
            Some(run),
            event_origin("engine:model-loop"),
            Event::ModelToolsPublished {
                attempt_id,
                tool_names,
                deferred_tool_names,
            },
        )
        .await
    }

    /// Streams one Oven attempt directly into the session actor and commits a
    /// complete turn only after strict lifecycle validation succeeds.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn stream_attempt(
        &self,
        active: &ActiveRun,
        run: RunId,
        policy: &FrozenRunPolicy,
        sticky_entry: &mut usize,
        replay_audit: &mut ReplayWarningAudit,
        prompt_events: super::messaging::claims::ClaimedPrompt,
        mut tools: Vec<ToolDefinition>,
    ) -> Result<AttemptTurn, EngineError> {
        let session = active.session;
        let cancellation = &active.cancellation;
        let chain = &policy.selected_suffix;
        // The fallback entry whose refusal of deferred tools was retried
        // without them, and why: it marks the model once a retry succeeds.
        let mut deferral_retry = None::<(usize, String)>;
        // The tools a retry published in place of the caller's.
        let mut republished = None::<Box<PublishedToolSet>>;
        // The system prompt the run started with; a checkpoint inside the run
        // may compose another, which its requests carry from then on
        // (`docs/site/specs/forever-sessions.md` section 5.2).
        let started_prompt = (
            policy.agent.composed_prompt.as_str(),
            &policy.agent.prompt_fingerprint,
        );
        // The checkpoint `tools` were published after: a later one starts a
        // new tool round, for the request right after it too.
        let log = self.inner.store.log(session)?;
        let mut tools_checkpoint = log.latest_checkpoint_seq();
        let outgoing_acp = log.latest_turn_model().and_then(|(turn, _)| {
            (turn > tools_checkpoint)
                .then(|| super::acp::handoff::outgoing_acp_agent(&log))
                .flatten()
        });
        let mut acp_fork_tried = false;
        let mut entry = *sticky_entry;
        let mut last_error = ModelError::invalid_request("model fallback chain is empty");
        let mut first_request = Some(prompt_events);
        while entry < chain.len() {
            let binding = &chain[entry];
            let model = policy::resolve_model(binding, &policy.runtime)?;
            let mut attempts = 0_u32;
            let mut standard_retries = 0_u32;
            let mut overload_retries = 0_u32;
            let mut context_recovery_attempted = false;
            // The one retry a thinking-binding mismatch gets, which the model
            // retry budget does not count.
            let mut replay_cut_retries = 0_u32;
            // Attempts a model refused for their images, each retried with
            // fewer (`docs/site/specs/image-limits.md`).
            let mut image_retries = 0_u32;
            // The one cut a model that binds its reasoning gets before a
            // request, when the prefix of earlier reasoning changed.
            let mut stale_reasoning_cut = false;
            loop {
                attempts += 1;
                let attempt_id = cookie_agent_protocol::AttemptId::new_v7();
                let mut request_claim = if let Some(snapshot) = first_request.take() {
                    snapshot
                } else {
                    self.prompt_events(session, run).await?
                };
                let request_events = Arc::clone(&request_claim.events);
                if let Some(from) = &outgoing_acp
                    && !acp_fork_tried
                    && crate::model_history::acp_compaction_needs_summary(&request_events)
                {
                    drop(request_events);
                    request_claim.forget_events();
                    request_claim.release().await?;
                    self.handoff_to_native(active, run, from).await?;
                    acp_fork_tried = true;
                    attempts -= 1;
                    continue;
                }
                let compaction_policy = self.internal_agent_policy(
                    InternalAgentKind::ContextCompaction,
                    policy,
                    Some(binding),
                )?;
                let uncompacted_events = Arc::clone(&request_events);
                let compacted = if outgoing_acp.is_some() {
                    // The first native turn uses the ACP handoff, not the
                    // normal automatic compactor or the ACP usage counter.
                    Ok(request_events)
                } else {
                    self.maybe_compact_context(CompactionInput {
                        reason: None,
                        handoff: None,
                        session,
                        run,
                        cancellation,
                        binding,
                        owner_policy: policy,
                        internal_policy: &compaction_policy,
                        tools: &tools,
                        events: request_events,
                        force: false,
                        overflow_recovery: false,
                        compacts_in_stream: model.compacts_in_stream(),
                        in_stream_window: None,
                        focus: None,
                        origin: event_origin("engine:auto-compact"),
                    })
                    .await
                };
                let request_events = match compacted {
                    Ok(events) => {
                        drop(uncompacted_events);
                        events
                    }
                    // A plugin refused this compaction: the request goes on
                    // uncompacted, as when the plugin cancels it.
                    Err(EngineError::CompactionCancelled(_) | EngineError::PluginHookFailed(_)) => {
                        uncompacted_events
                    }
                    Err(error) => return Err(error),
                };
                let request_events = self
                    .tools_after_checkpoint(
                        session,
                        run,
                        policy,
                        &mut tools_checkpoint,
                        &mut tools,
                        deferral_retry
                            .as_ref()
                            .is_some_and(|(retried, _)| *retried == entry),
                    )
                    .await?
                    .unwrap_or(request_events);
                // A provider window alone that this request cannot use is
                // summarized from the log first, once (native compaction spec
                // section 7).
                let (request_events, mut context) = match self.request_context(
                    &request_events,
                    binding,
                    crate::model_history::prompt_in_force(&request_events, started_prompt).0,
                    model.model().as_ref(),
                ) {
                    Err(EngineError::ModelHistory(
                        crate::model_history::HistoryError::UnsummarizedNativeCheckpoint,
                    )) => {
                        if let Some(from) = &outgoing_acp
                            && !acp_fork_tried
                        {
                            drop(request_events);
                            request_claim.forget_events();
                            request_claim.release().await?;
                            self.handoff_to_native(active, run, from).await?;
                            acp_fork_tried = true;
                            attempts -= 1;
                            continue;
                        }
                        if outgoing_acp.is_some() {
                            return Err(EngineError::Acp(
                                "the ACP handoff did not produce a replayable summary".into(),
                            ));
                        }
                        let request_events = self
                            .maybe_compact_context(CompactionInput {
                                reason: None,
                                handoff: None,
                                session,
                                run,
                                cancellation,
                                binding,
                                owner_policy: policy,
                                internal_policy: &compaction_policy,
                                tools: &tools,
                                events: request_events,
                                force: true,
                                overflow_recovery: false,
                                compacts_in_stream: model.compacts_in_stream(),
                                in_stream_window: None,
                                focus: None,
                                origin: event_origin("engine:auto-compact"),
                            })
                            .await?;
                        let request_events = self
                            .tools_after_checkpoint(
                                session,
                                run,
                                policy,
                                &mut tools_checkpoint,
                                &mut tools,
                                deferral_retry
                                    .as_ref()
                                    .is_some_and(|(retried, _)| *retried == entry),
                            )
                            .await?
                            .unwrap_or(request_events);
                        let context = self.request_context(
                            &request_events,
                            binding,
                            crate::model_history::prompt_in_force(&request_events, started_prompt)
                                .0,
                            model.model().as_ref(),
                        )?;
                        (request_events, context)
                    }
                    context => (request_events, context?),
                };
                if let Some(from) = &outgoing_acp
                    && !acp_fork_tried
                    && let Some(budget) = policy::input_token_budget(
                        binding,
                        policy::effective_max_output_tokens(
                            binding,
                            policy.agent.max_output_tokens,
                        ),
                    )
                    && self.estimated_request_tokens(session, &context.history, &tools)? > budget
                {
                    drop(request_events);
                    request_claim.forget_events();
                    request_claim.release().await?;
                    self.handoff_to_native(active, run, from).await?;
                    acp_fork_tried = true;
                    attempts -= 1;
                    continue;
                }
                let capabilities = policy
                    .model_capabilities(binding)
                    .ok_or(EngineError::NoRunnableModel)?;
                let adapter = binding.descriptor.adapter_id.as_str();
                let tool_media = policy::tool_input_media(adapter, &capabilities);
                let user_media = policy::user_input_media(adapter, &capabilities);
                // Media this attempt's model does not take becomes a
                // placeholder, then the limits apply to what is left: before
                // the prefix is fingerprinted, so a removed image counts as
                // the change it is (`docs/site/specs/image-limits.md`).
                crate::media::fit_media(
                    &mut context.history,
                    &binding.selection.model,
                    &user_media,
                    &tool_media,
                );
                let binds_prefix = binding.descriptor.capabilities.replay.reasoning_binding
                    == oven_sdk::ReasoningBinding::Prefix;
                let image_limits = crate::media::ImageLimits::learned(
                    request_events.iter().map(|event| &**event),
                    &wire_model(binding),
                );
                let untrimmed = binds_prefix.then(|| context.history.clone());
                let trimmed = crate::media::elide_excess_media(
                    &mut context.history,
                    &capabilities,
                    &image_limits,
                );
                let untrimmed = untrimmed.filter(|_| trimmed);
                // On a model that binds its reasoning to its prefix, reasoning
                // made in a prefix that changed since is cut before the request
                // is sent (frozen context spec, section 4).
                let prefix_fingerprints = binds_prefix
                    .then(|| fingerprints_of(&context.history, &tools))
                    .transpose()?;
                if let Some(fingerprints) = &prefix_fingerprints
                    && !stale_reasoning_cut
                    && let Some(cause) = reasoning_cut_cause(
                        &context.history,
                        untrimmed.as_deref(),
                        &context.assistant_prefixes,
                        fingerprints,
                        &tools,
                        &request_events,
                    )?
                {
                    stale_reasoning_cut = true;
                    drop(request_events);
                    self.cut_native_replay(session, run, cause, Vec::new())
                        .await?;
                    attempts -= 1;
                    continue;
                }
                let prefix_fingerprint = prefix_fingerprints.map(|fingerprints| fingerprints.whole);
                let prompt_fingerprint =
                    crate::model_history::prompt_in_force(&request_events, started_prompt)
                        .1
                        .clone();
                let input_through_seq = request_events.last().map_or(0, |event| event.seq);
                let carries_window = context.native_context.is_some()
                    || crate::model_history::carries_compaction_item(&context.history, binding);
                let pinned_turns = context.pinned_turns;
                // The context is built from the snapshot alone, so it is built
                // first: a snapshot still held when the attempt is appended,
                // or through the call, makes each append copy the event list.
                drop(request_events);
                request_claim.forget_events();
                // The checkpoint must precede the attempt that consumes the
                // compacted context: consumers anchor a turn's transcript item
                // to `ModelAttemptStarted`, so emitting it before compaction
                // would render post-compaction output above the compaction
                // marker. Compaction itself does not depend on the attempt.
                let attempt_ordinal = self.inner.store.log(session)?.visible_run_attempts(run) + 1;
                self.append(
                    session,
                    Some(run),
                    event_origin("engine:model-loop"),
                    Event::ModelAttemptStarted {
                        attempt_id,
                        attempt_ordinal,
                        fallback_index: entry as u32,
                        retry_ordinal: attempts - 1,
                        resolved_model: wire_model(binding),
                        prompt_fingerprint,
                    },
                )
                .await?;
                let replay_preflight = context.replay_decisions;
                let turn_context = Arc::new(TurnAgentContext {
                    agent: policy.agent.agent.clone(),
                    model: binding.selection.model.clone(),
                    adapter: policy::wire_adapter(adapter),
                    input_media: tool_media,
                });
                let mut request = ModelRequest::new(context.history)
                    .with_tools(tools.clone())
                    .with_header_context(self.model_header_context(session)?);
                // Each user file's label says whether the request carries
                // the file, before plugins and prompt-cache placement see it.
                let file_labels = context.file_labels;
                let file_tools = crate::media::FileTools::of(&request);
                crate::media::settle_file_labels(
                    &mut request.history,
                    &file_labels,
                    &turn_context.input_media,
                    file_tools,
                );
                request.inference.max_output_tokens =
                    policy::effective_max_output_tokens(binding, policy.agent.max_output_tokens);
                if let Some(native_context) = context.native_context {
                    request = request.with_native_context(native_context);
                }
                let cache_strategy = policy.cache_strategy(binding, session);
                let mut request =
                    model.prepare_request_before_cache_strategy(request, cache_strategy.as_ref());
                if model.compacts_in_stream()
                    && let Some(threshold) = self.in_stream_compact_threshold(binding, policy)
                {
                    request = model.with_compact_threshold(request, threshold);
                }
                // A request that starts at the latest server-side compaction
                // item keeps the context pinned before the conversation
                // (chatgpt-sign-in spec, section 7.4).
                request = model.with_compaction_kept_turns(request, pinned_turns);
                let context_id = crate::plugin::plugin_context_id();
                // Serialized once and refreshed only after a plugin replaces the request.
                let mut extension_view = None;
                let mut hook_failure = None;
                for hooked in self
                    .inner
                    .plugins
                    .interception_plugins(ExtensionInterceptionHook::ModelBeforeRequest)
                {
                    let plugin = hooked.name.clone();
                    let messages = extension_view
                        .get_or_insert_with(|| {
                            crate::plugin::hook_views::history_view(&request.history)
                        })
                        .clone();
                    let result = self.inner.plugins.intercept_named::<_, cookie_agent_protocol::ExtensionModelBeforeRequestResult>(
                        &plugin,
                        cookie_agent_protocol::PLUGIN_INTERCEPT_MODEL_BEFORE_REQUEST_METHOD,
                        &cookie_agent_protocol::ExtensionModelBeforeRequestParams {
                            session_id: session,
                            context_id: context_id.clone(),
                            attempt_id,
                            messages,
                            model: cookie_agent_protocol::HookModel::of(&wire_model(binding)),
                            params: extension_model_params(&request),
                        },
                        Some(session),
                        Some(&context_id),
                    ).await;
                    match result {
                        Ok(result)
                            if result.action
                                == cookie_agent_protocol::ExtensionModelBeforeRequestAction::Keep
                                && result.params_adjustments.is_none() => {}
                        Ok(result) => {
                            let candidate = (|| {
                                let mut candidate = request.clone();
                                match result.action {
                                    cookie_agent_protocol::ExtensionModelBeforeRequestAction::Keep => {}
                                    cookie_agent_protocol::ExtensionModelBeforeRequestAction::Replace => {
                                        let messages = result.messages.ok_or_else(|| {
                                            Box::new(ModelError::invalid_request(
                                                "replace requires messages",
                                            ))
                                        })?;
                                        candidate.history =
                                            crate::plugin::hook_views::history_from_view(
                                                &candidate.history,
                                                messages,
                                            )
                                            .map_err(|error| {
                                                Box::new(ModelError::invalid_request(error))
                                            })?;
                                    }
                                }
                                if let Some(adjustments) = result.params_adjustments {
                                    apply_model_params(&mut candidate, adjustments);
                                }
                                model
                                    .model()
                                    .validate_request(&candidate)
                                    .map_err(Box::new)?;
                                Ok::<_, Box<ModelError>>(candidate)
                            })();
                            match candidate {
                                Ok(candidate) => {
                                    request = candidate;
                                    extension_view = None;
                                }
                                Err(error) => self.record_plugin_diagnostic(
                                    session,
                                    plugin,
                                    PluginDiagnosticKind::InvalidModification,
                                    format!("invalid model request interception result: {error}"),
                                ),
                            }
                        }
                        Err(error) => {
                            hook_failure = self.hook_failed(
                                session,
                                &hooked,
                                ExtensionInterceptionHook::ModelBeforeRequest,
                                error,
                            );
                            if hook_failure.is_some() {
                                break;
                            }
                        }
                    }
                }
                if let Some(failure) = hook_failure {
                    return Err(self
                        .abandon_attempt_for_hook(
                            session,
                            run,
                            attempt_id,
                            &mut request_claim,
                            failure,
                        )
                        .await);
                }
                request = model.apply_prompt_cache_strategy(request, cache_strategy.as_ref());
                request.header_context = self.model_header_context(session)?;
                // Re-applied after interception in case a plugin added media; a no-op otherwise.
                crate::media::fit_media(
                    &mut request.history,
                    &binding.selection.model,
                    &user_media,
                    &turn_context.input_media,
                );
                crate::media::elide_excess_media(
                    &mut request.history,
                    &capabilities,
                    &image_limits,
                );
                let file_tools = crate::media::FileTools::of(&request);
                crate::media::settle_file_labels(
                    &mut request.history,
                    &file_labels,
                    &turn_context.input_media,
                    file_tools,
                );
                crate::deferred_tools::drop_undeclared_loads(&mut request);
                let prompt_fingerprint = request_fingerprint(&request)?;
                self.record_model_tools(session, run, attempt_id, &request, binding)
                    .await?;
                self.append(
                    session,
                    Some(run),
                    event_origin("engine:model-loop"),
                    Event::ModelRequestPrepared {
                        attempt_id,
                        prompt_fingerprint,
                    },
                )
                .await?;
                let serialized_context_bytes = super::compaction::serialized_fit_request_bytes(
                    &request.history,
                    &request.tools,
                )?;
                let abort = AbortBridge::new(cancellation.clone());
                let capture = self
                    .inner
                    .config
                    .load()
                    .runtime
                    .model_diagnostics
                    .capture_failed_requests
                    .then(super::model_diagnostics::RequestCapture::default);
                let signal = capture
                    .as_ref()
                    .map_or_else(|| abort.signal(), |capture| capture.observe(abort.signal()));
                let scoped_visibility = context.scoped_instructions.in_request(&request.history);
                let sent_images = crate::media::image_load(&mut request.history);
                let response = tokio::select! {
                    result = model.model().stream(request, signal) => result,
                    _ = cancellation.cancelled() => {
                        abort.abort();
                        Err(ModelError::abort("model request was cancelled"))
                    }
                };
                let resolved_model = wire_model(binding);
                let adapter_decisions = response.as_ref().map_or(&[][..], |response| {
                    response.request.replay.decisions.as_slice()
                });
                let warnings = replay_audit.new_warnings(
                    &resolved_model,
                    replay_warnings(adapter_decisions, binding, &replay_preflight),
                );
                if !warnings.is_empty() {
                    let remembered = warnings
                        .iter()
                        .map(|warning| warning.disposition.clone())
                        .collect::<Vec<_>>();
                    if self
                        .append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::ModelReplayEvaluated {
                                attempt_id,
                                resolved_model: resolved_model.clone(),
                                ordered_decisions: warnings,
                                base_attempt_id: None,
                            },
                        )
                        .await
                        .is_ok()
                    {
                        replay_audit.remember(resolved_model, remembered);
                    }
                }
                let (result, meaningful_output, partial, telemetry) = match response {
                    Ok(response) => {
                        let oven_sdk::StreamResponse {
                            mut stream,
                            request,
                            response,
                        } = response;
                        let mut accumulator = TurnAccumulator::default();
                        let mut failure = None;
                        let mut meaningful_output = false;
                        let mut streaming_kind = None;
                        loop {
                            let item = tokio::select! {
                                item = stream.next() => item,
                                _ = cancellation.cancelled() => {
                                    abort.abort();
                                    failure = Some(Box::new(ModelError::abort("model stream was cancelled")));
                                    break;
                                }
                            };
                            let Some(item) = item else { break };
                            match item {
                                Ok(part) => match accumulator.push(part) {
                                    Ok(effect) => {
                                        meaningful_output |= effect.meaningful;
                                        // Deltas are live-only: the committed
                                        // turn is their durable record. Some
                                        // providers emit empty content chunks,
                                        // which carry nothing to show.
                                        let text_delta =
                                            effect.text_delta.filter(|text| !text.is_empty());
                                        let reasoning_delta =
                                            effect.reasoning_delta.filter(|text| !text.is_empty());
                                        // Where and when each streamed part
                                        // began is durable even though its
                                        // output is not: views order the
                                        // attempt against inputs that arrive
                                        // while it streams, and time thinking.
                                        if let Some(text) = text_delta {
                                            self.mark_output_part(
                                                session,
                                                run,
                                                attempt_id,
                                                &mut streaming_kind,
                                                StreamedOutputKind::Text,
                                            )
                                            .await?;
                                            self.publish_transient(
                                                session,
                                                run,
                                                Event::TextDelta { attempt_id, text },
                                            );
                                        }
                                        if let Some(text) = reasoning_delta {
                                            self.mark_output_part(
                                                session,
                                                run,
                                                attempt_id,
                                                &mut streaming_kind,
                                                StreamedOutputKind::Reasoning,
                                            )
                                            .await?;
                                            self.publish_transient(
                                                session,
                                                run,
                                                Event::ReasoningDelta { attempt_id, text },
                                            );
                                        }
                                    }
                                    Err(error) => {
                                        failure = Some(error);
                                        break;
                                    }
                                },
                                Err(error) => {
                                    failure = Some(Box::new(error));
                                    break;
                                }
                            }
                        }
                        let telemetry = ResponseTelemetry {
                            response_metadata: response.response_metadata,
                            http_status: response.http_status,
                            request_id: response.request_id,
                            provider_metadata: request.provider_metadata,
                        };
                        let (completed, partial) = match failure {
                            Some(error) => (Err(error), Some(accumulator)),
                            None => (accumulator.finish(), None),
                        };
                        let completed = completed.map(|mut turn| {
                            telemetry.merge_into(&mut turn);
                            turn
                        });
                        (completed, meaningful_output, partial, Some(telemetry))
                    }
                    Err(error) => (Err(Box::new(error)), false, None, None),
                };
                // An `Abort` fails the run, but its partial turn is committed
                // first (below). That commit must happen under the still-held
                // claim lease, so the early release is deferred for it.
                let defer_release_for_abort = result.as_ref().is_err_and(|error| {
                    error.kind == oven_sdk::ModelErrorKind::Abort
                        && classify_model_error(error) == ErrorPolicy::FailRun
                });
                if result.is_err() && !defer_release_for_abort {
                    request_claim.release().await?;
                }
                // A provider that refuses the window this request carried is
                // marked, so later requests use the summary; this one fails
                // with the provider's error as any refusal does.
                if carries_window
                    && let Err(error) = &result
                    && let Some(reason) = crate::native_compaction::rejected_window_reason(error)
                {
                    self.inner.native_compaction.mark(
                        binding,
                        crate::native_compaction::MarkState::RejectsWindows,
                        reason,
                    );
                }
                if let Err(error) = &result
                    && error.kind != oven_sdk::ModelErrorKind::Abort
                    && !cancellation.is_cancelled()
                    && self
                        .inner
                        .config
                        .load()
                        .runtime
                        .model_diagnostics
                        .capture_failed_requests
                    && let Some(capture) = capture
                    && let Some(body) = capture.take()
                {
                    self.inner.model_diagnostics.save(attempt_id, body).await;
                }
                // A request with deferred tools the model refused is tried
                // once more with every tool up front; its success marks the
                // model (deferred tools in cookie, section 9).
                let mut deferral_reason = match &result {
                    Err(error)
                        if !meaningful_output
                            && deferral_retry.is_none()
                            && !is_thinking_binding_mismatch(error)
                            && tools.iter().any(ToolDefinition::is_deferred) =>
                    {
                        crate::deferred_tools::record::retry_reason(
                            error,
                            cookie_agent_models::DeferredToolsSupport::of_descriptor(
                                &binding.descriptor,
                            ),
                        )
                    }
                    _ => None,
                };
                // A refusal for the images the request carried teaches a
                // limit; the attempt is sent again within it
                // (`docs/site/specs/image-limits.md`).
                let image_limit = match &result {
                    Err(error) if !meaningful_output && image_retries < MAX_IMAGE_RETRIES => {
                        crate::media::image_limit_from_error(error, sent_images)
                    }
                    _ => None,
                };
                match result {
                    Err(error) if image_limit.is_some() => {
                        let limit = image_limit.expect("checked by the guard");
                        image_retries += 1;
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        // What earlier refusals taught stays: the new limit
                        // is the tighter of both.
                        let learned = limit.tighter(image_limits);
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::ImageLimitLearned {
                                attempt_id,
                                resolved_model: wire_model(binding),
                                max_count: learned.max_count,
                                max_bytes: learned.max_bytes,
                            },
                        )
                        .await?;
                        continue;
                    }
                    Ok(mut turn) => {
                        // The model completed even if persistence or a hook rejects its turn.
                        let resolved_model = wire_model(binding);
                        let usage = crate::model_history::persist_usage(
                            turn.finish.usage.clone(),
                            &turn.message.content,
                        );
                        let dashboard_cost = crate::usage::estimated_cost_pico_usd(
                            &resolved_model,
                            &usage,
                            &self.inner.config.load().runtime.pricing,
                            &*self.inner.model_manager.current(),
                        );
                        self.record_native_dashboard_usage(
                            session,
                            &policy.agent.agent,
                            &resolved_model,
                            &usage,
                            dashboard_cost,
                        );
                        if let Some((_, reason)) =
                            deferral_retry.take_if(|(retried, _)| *retried == entry)
                        {
                            self.inner.deferred_tools_record.mark(binding, reason);
                        }
                        // Provider tool-call names that persist-time
                        // normalization rewrites are tracked by model call ID so
                        // dispatch can refuse a normalized alias instead of
                        // executing a real tool with the coerced name.
                        let raw_tool_names = turn
                            .message
                            .content
                            .iter()
                            .filter_map(|part| match part {
                                oven_sdk::AssistantPart::ToolCall(call) => {
                                    Some((call.id.clone(), call.name.clone()))
                                }
                                _ => None,
                            })
                            .collect::<HashMap<_, _>>();
                        let reasoning_transformations =
                            std::mem::take(&mut turn.finish.reasoning_transformations);
                        // The server compacted the context in the stream: its
                        // latest compaction item becomes the window of a
                        // checkpoint over what this request saw.
                        let compaction_window = model
                            .compacts_in_stream()
                            .then(|| {
                                turn.finish.native_replay.as_ref().and_then(|artifact| {
                                    oven_sdk::replay::responses_compaction_window(
                                        artifact,
                                        &turn.message.content,
                                    )
                                })
                            })
                            .flatten();
                        let (mut turn, warnings) =
                            persist_turn(turn, &self.inner.artifacts, session, binding)?;
                        let normalized_names = turn
                            .content
                            .iter()
                            .filter_map(|part| match part {
                                PersistedAssistantPart::ToolCall { id, name, .. } => raw_tool_names
                                    .get(id.as_str())
                                    .filter(|raw| raw.as_str() != name.as_str())
                                    .map(|_| (id.as_str().to_owned(), name.as_str().to_owned())),
                                _ => None,
                            })
                            .collect::<HashMap<_, _>>();
                        let mut hook_failure = None;
                        for hooked in self
                            .inner
                            .plugins
                            .interception_plugins(ExtensionInterceptionHook::MessageEnd)
                        {
                            let plugin = hooked.name.clone();
                            let result = self.inner.plugins.intercept_named::<_, cookie_agent_protocol::ExtensionMessageEndResult>(
                                &plugin,
                                cookie_agent_protocol::PLUGIN_INTERCEPT_MESSAGE_END_METHOD,
                                &cookie_agent_protocol::ExtensionMessageEndParams {
                                    session_id: session,
                                    context_id: context_id.clone(),
                                    attempt_id,
                                    content: crate::plugin::hook_views::assistant_view(&turn.content),
                                },
                                Some(session), Some(&context_id),
                            ).await;
                            match result {
                                Ok(result) if result.action == cookie_agent_protocol::ExtensionMessageEndAction::Replace => {
                                    if let Some(content) = result.content {
                                        let candidate = crate::plugin::hook_views::assistant_from_view(&turn.content, content)
                                            .and_then(|content| {
                                                let mut candidate = turn.clone();
                                                candidate.content = content;
                                                candidate
                                                    .validate_for(&wire_model(binding))
                                                    .map(|()| candidate)
                                                    .map_err(|error| error.to_string())
                                            });
                                        match candidate {
                                            Ok(candidate) => turn = candidate,
                                            Err(error) => self.record_plugin_diagnostic(session, plugin, PluginDiagnosticKind::InvalidModification, format!("invalid message replacement: {error}")),
                                        }
                                    }
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    hook_failure = self.hook_failed(
                                        session,
                                        &hooked,
                                        ExtensionInterceptionHook::MessageEnd,
                                        error,
                                    );
                                    if hook_failure.is_some() {
                                        break;
                                    }
                                }
                            }
                        }
                        if let Some(failure) = hook_failure {
                            return Err(self
                                .abandon_attempt_for_hook(
                                    session,
                                    run,
                                    attempt_id,
                                    &mut request_claim,
                                    failure,
                                )
                                .await);
                        }
                        // Only flag calls whose final persisted name is still the
                        // normalization output; a plugin that rewrites the name
                        // takes responsibility for it.
                        let normalized_tool_calls = turn
                            .content
                            .iter()
                            .filter_map(|part| match part {
                                PersistedAssistantPart::ToolCall { id, name, .. } => {
                                    normalized_names
                                        .get(id.as_str())
                                        .filter(|normalized| normalized.as_str() == name.as_str())
                                        .map(|_| id.as_str().to_owned())
                                }
                                _ => None,
                            })
                            .collect::<HashSet<_>>();
                        let estimated_cost_pico_usd = crate::usage::estimated_cost_pico_usd(
                            &resolved_model,
                            &turn.usage,
                            &self.inner.config.load().runtime.pricing,
                            &*self.inner.model_manager.current(),
                        );
                        let model_turn_seq = self.next_model_turn_seq(session)?;
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::ModelTurnCommitted {
                                attempt_id,
                                model_turn_seq,
                                resolved_model,
                                input_through_seq,
                                turn: turn.clone(),
                                warnings,
                                prefix_fingerprint: prefix_fingerprint.clone(),
                            },
                        )
                        .await?;
                        self.attach_turn(session, model_turn_seq, &turn, &policy.agent, None);
                        request_claim.release().await?;
                        self.note_reasoning_transformations(
                            session,
                            run,
                            &reasoning_transformations,
                        )
                        .await?;
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::ModelUsageRecorded {
                                cache_ttl: self.stamp_cache_ttl(
                                    policy.cache_strategy(binding, session).as_ref(),
                                    binding,
                                ),
                                model_turn_seq,
                                agent_id: policy.agent.agent.clone(),
                                resolved_model: wire_model(binding),
                                usage: turn.usage.clone(),
                                estimated_cost_pico_usd,
                            },
                        )
                        .await?;
                        self.inner
                            .compaction
                            .context_token_estimators
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .entry(session)
                            .or_default()
                            .record_committed_turn(
                                serialized_context_bytes,
                                turn.usage.input_tokens,
                            );
                        if let Some(window) = compaction_window {
                            match crate::model_history::persist_native_context(window, binding) {
                                Ok(window) => self.spawn_in_stream_checkpoint(
                                    session,
                                    run,
                                    binding.clone(),
                                    policy.clone(),
                                    tools.clone(),
                                    cookie_agent_protocol::CheckpointNativeWindow {
                                        window,
                                        source_through_seq: input_through_seq,
                                    },
                                ),
                                Err(error) => tracing::warn!(
                                    %session,
                                    %error,
                                    "a server-side compaction could not be recorded"
                                ),
                            }
                        }
                        if !matches!(
                            self.inner.store.origin(session)?,
                            cookie_agent_protocol::SessionOrigin::Delegated { .. }
                        ) {
                            let title_policy = self.internal_agent_policy(
                                InternalAgentKind::SessionTitle,
                                policy,
                                Some(binding),
                            )?;
                            self.maybe_generate_session_title(
                                session,
                                run,
                                input_through_seq,
                                cancellation,
                                &title_policy,
                            )
                            .await?;
                        }
                        return Ok(AttemptTurn {
                            turn,
                            model_turn_seq,
                            turn_context,
                            scoped_visibility,
                            normalized_tool_calls,
                            republished: republished.take(),
                        });
                    }
                    Err(error)
                        if error.kind == oven_sdk::ModelErrorKind::ContextLength
                            && !meaningful_output
                            && !context_recovery_attempted =>
                    {
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        if let Some(from) = &outgoing_acp {
                            if acp_fork_tried {
                                return Err(EngineError::Acp(format!(
                                    "the summary from `{from}` is still too long for `{}`; \
                                     switch back to `{from}` or choose a native model with more context",
                                    binding.selection.model,
                                )));
                            }
                            request_claim.release().await?;
                            self.handoff_to_native(active, run, from).await?;
                            acp_fork_tried = true;
                            continue;
                        }
                        context_recovery_attempted = true;
                        let before = self.inner.store.log(session)?.latest_checkpoint_seq();
                        let mut recovery_claim = self.prompt_events(session, run).await?;
                        let recovery_policy = self.internal_agent_policy(
                            InternalAgentKind::ContextCompaction,
                            policy,
                            Some(binding),
                        )?;
                        match self
                            .maybe_compact_context(CompactionInput {
                                reason: None,
                                handoff: None,
                                session,
                                run,
                                cancellation,
                                binding,
                                owner_policy: policy,
                                internal_policy: &recovery_policy,
                                tools: &tools,
                                events: Arc::clone(&recovery_claim.events),
                                force: true,
                                overflow_recovery: true,
                                compacts_in_stream: model.compacts_in_stream(),
                                in_stream_window: None,
                                focus: None,
                                origin: event_origin("engine:auto-compact"),
                            })
                            .await
                        {
                            Ok(_)
                            | Err(
                                EngineError::CompactionCancelled(_)
                                | EngineError::PluginHookFailed(_),
                            ) => {}
                            Err(error) => return Err(error),
                        }
                        recovery_claim.release().await?;
                        let after = self.inner.store.log(session)?.latest_checkpoint_seq();
                        if after > before {
                            continue;
                        }
                        return Err(EngineError::Model(error));
                    }
                    Err(error)
                        if is_thinking_binding_mismatch(&error)
                            && !meaningful_output
                            && replay_cut_retries == 0 =>
                    {
                        // The cut goes first, so a client meeting the
                        // abandoned attempt knows it was recovered and shows
                        // the cut instead of the refusal.
                        replay_cut_retries = 1;
                        self.cut_native_replay(
                            session,
                            run,
                            cookie_agent_protocol::ReplayCutCause::Refused,
                            Vec::new(),
                        )
                        .await?;
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        continue;
                    }
                    Err(error) if deferral_reason.is_some() => {
                        let reason = deferral_reason.take().expect("checked by the guard");
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        // Retried with the deferred tools behind
                        // `tool_search` and `tool_call`.
                        let mut forced = self.published_tool_definitions_in(
                            session,
                            policy,
                            DeferralMode::Call,
                        )?;
                        for payload in std::mem::take(&mut forced.pending) {
                            self.append(
                                session,
                                Some(run),
                                event_origin("engine:deferred-tools"),
                                payload,
                            )
                            .await?;
                        }
                        tools = std::mem::take(&mut forced.definitions);
                        republished = Some(Box::new(forced));
                        deferral_retry = Some((entry, reason));
                        continue;
                    }
                    Err(error) if classify_model_error(&error) == ErrorPolicy::FailRun => {
                        // A user interrupt aborts the attempt mid-stream; the
                        // partial text and reasoning are already visible, so
                        // commit them as an aborted turn before recording the
                        // abandonment. Only an abort salvages: every other
                        // `FailRun` kind never leaves user-meaningful output.
                        if error.kind == oven_sdk::ModelErrorKind::Abort
                            && let Some(mut turn) = partial.and_then(TurnAccumulator::partial)
                        {
                            // The response head arrived before the stream died,
                            // so an in-flight abort still carries the provider
                            // telemetry a normal commit would have attached. A
                            // request-level cancel that never reached a response
                            // has none, and this is skipped.
                            if let Some(telemetry) = &telemetry {
                                telemetry.merge_into(&mut turn);
                            }
                            let (turn, warnings) =
                                persist_turn(turn, &self.inner.artifacts, session, binding)?;
                            // MessageEnd interception is deliberately skipped:
                            // a replacement assumes a finished model message,
                            // and no plugin output can repair a truncated one.
                            let model_turn_seq = self.next_model_turn_seq(session)?;
                            self.append(
                                session,
                                Some(run),
                                event_origin("engine:model-loop"),
                                Event::ModelTurnCommitted {
                                    attempt_id,
                                    model_turn_seq,
                                    resolved_model: wire_model(binding),
                                    input_through_seq,
                                    turn: turn.clone(),
                                    warnings,
                                    prefix_fingerprint: prefix_fingerprint.clone(),
                                },
                            )
                            .await?;
                            self.attach_turn(session, model_turn_seq, &turn, &policy.agent, None);
                            // No `ModelUsageRecorded`: an interrupted stream has
                            // no trustworthy usage, and the usage fold skips a
                            // commit whose usage carries no observed tokens.
                        }
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        // The claim stayed held through the partial commit and
                        // the abandonment; release it once both are durable.
                        request_claim.release().await?;
                        return Err(EngineError::Model(error));
                    }
                    Err(error)
                        if is_overload_retry(&error)
                            && retry_budget_allows(
                                policy.model_retry.overload_retries,
                                overload_retries,
                            ) =>
                    {
                        overload_retries += 1;
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        tokio::select! {
                            _ = self.sleep_before_model_retry(model_retry_delay(
                                attempts - 1,
                                error.diagnostics.retry_after,
                                attempt_id.0.as_u128() as u64,
                                std::time::Duration::from_millis(
                                    policy.model_retry.backoff_ceiling_ms,
                                ),
                            )) => {}
                            _ = cancellation.cancelled() => return Err(ModelError::abort("model retry was cancelled").into()),
                        }
                    }
                    Err(error)
                        if !is_overload_retry(&error)
                            && standard_retry_budget(
                                &error,
                                policy.model_retry.standard_retries,
                            )
                            .is_some_and(|budget| {
                                retry_budget_allows(budget, standard_retries)
                            }) =>
                    {
                        standard_retries += 1;
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        tokio::select! {
                            _ = self.sleep_before_model_retry(model_retry_delay(
                                attempts - 1,
                                error.diagnostics.retry_after,
                                attempt_id.0.as_u128() as u64,
                                std::time::Duration::from_millis(
                                    policy.model_retry.backoff_ceiling_ms,
                                ),
                            )) => {}
                            _ = cancellation.cancelled() => return Err(ModelError::abort("model retry was cancelled").into()),
                        }
                    }
                    Err(error) => {
                        self.append(
                            session,
                            Some(run),
                            event_origin("engine:model-loop"),
                            Event::AttemptAbandoned {
                                attempt_id,
                                model_error: Some(model_error_summary(&error)),
                            },
                        )
                        .await?;
                        last_error = *error;
                        break;
                    }
                }
            }
            let Some(next) = chain.get(entry + 1) else {
                return Err(last_error.into());
            };
            let context_id = crate::plugin::plugin_context_id();
            let mut selection_blocked = false;
            for hooked in self
                .inner
                .plugins
                .interception_plugins(ExtensionInterceptionHook::ModelBeforeSelect)
            {
                let plugin = hooked.name.clone();
                let result = self
                    .inner
                    .plugins
                    .intercept_named::<_, cookie_agent_protocol::ExtensionAllowBlockResult>(
                        &plugin,
                        cookie_agent_protocol::PLUGIN_INTERCEPT_MODEL_BEFORE_SELECT_METHOD,
                        &cookie_agent_protocol::ExtensionModelBeforeSelectParams {
                            session_id: session,
                            context_id: context_id.clone(),
                            from: Some(binding.selection.clone()),
                            to: next.selection.clone(),
                            source: cookie_agent_protocol::ExtensionModelSelectSource::Fallback,
                        },
                        Some(session),
                        Some(&context_id),
                    )
                    .await;
                match result {
                    Ok(result)
                        if result.action
                            == cookie_agent_protocol::ExtensionAllowBlockAction::Block =>
                    {
                        let reason = result
                            .reason
                            .unwrap_or_else(|| format!("model fallback blocked by {plugin}"));
                        self.record_plugin_diagnostic(
                            session,
                            plugin,
                            PluginDiagnosticKind::HookBlocked,
                            reason,
                        );
                        selection_blocked = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if let Some(failure) = self.hook_failed(
                            session,
                            &hooked,
                            ExtensionInterceptionHook::ModelBeforeSelect,
                            error,
                        ) {
                            return Err(EngineError::PluginHookFailed(failure));
                        }
                    }
                }
            }
            if selection_blocked {
                return Err(last_error.into());
            }
            self.append(
                session,
                Some(run),
                event_origin("engine:model-loop"),
                Event::ModelFallback {
                    from: wire_model(binding),
                    to: wire_model(next),
                    from_fallback_index: entry as u32,
                    to_fallback_index: entry as u32 + 1,
                    error: model_error_summary(&last_error),
                    attempts_on_from: attempts,
                },
            )
            .await?;
            entry += 1;
            *sticky_entry = entry;
            if let Ok(active_runs) = self.inner.sessions.active.lock()
                && let Some(active) = active_runs.get(&run)
            {
                active.fallback_index.store(entry as u64, Ordering::Release);
            }
        }
        Err(last_error.into())
    }

    /// Records a failed call of `hook` to `plugin`. Returns the failure
    /// when the plugin blocks on the hook's failure (`on_error = block`), so
    /// that the caller blocks or refuses the operation the hook guards;
    /// otherwise the operation goes on.
    pub(super) fn hook_failed(
        &self,
        session: SessionId,
        plugin: &crate::plugin::HookPlugin,
        hook: ExtensionInterceptionHook,
        error: crate::plugin::InterceptError,
    ) -> Option<crate::PluginHookFailure> {
        let blocks = plugin.on_error == cookie_agent_protocol::ExtensionHookOnError::Block;
        // The outcome leads, since a long reason is cut.
        let outcome = if blocks {
            "so the operation was blocked (on_error = block)"
        } else {
            "and the operation went on (on_error = allow)"
        };
        self.record_plugin_diagnostic(
            session,
            plugin.name.clone(),
            error.kind(),
            format!("the {hook} hook failed, {outcome}: it {}", error.reason()),
        );
        blocks.then(|| crate::PluginHookFailure {
            plugin: plugin.name.clone(),
            hook,
            reason: error.reason(),
        })
    }

    /// Ends an attempt that a plugin's failed hook blocked: the attempt is
    /// abandoned without a model error, its claim is released, and the run
    /// fails with the hook's failure.
    async fn abandon_attempt_for_hook(
        &self,
        session: SessionId,
        run: RunId,
        attempt_id: cookie_agent_protocol::AttemptId,
        request_claim: &mut super::messaging::claims::ClaimedPrompt,
        failure: crate::PluginHookFailure,
    ) -> EngineError {
        if let Err(error) = self
            .append(
                session,
                Some(run),
                event_origin("engine:model-loop"),
                Event::AttemptAbandoned {
                    attempt_id,
                    model_error: None,
                },
            )
            .await
        {
            return error;
        }
        if let Err(error) = request_claim.release().await {
            return error;
        }
        EngineError::PluginHookFailed(failure)
    }

    /// Acts on what the provider reported doing to replayed reasoning: a
    /// dropped block means it saw less than the history holds, so the
    /// reasoning of every turn so far, this one included, is cut; a block it
    /// let through though its prefix changed is reported as drift (frozen
    /// context spec, section 5).
    async fn note_reasoning_transformations(
        &self,
        session: SessionId,
        run: RunId,
        transformations: &[oven_sdk::ReasoningTransformation],
    ) -> Result<(), EngineError> {
        use oven_sdk::ReasoningTransformationKind;
        let count = |kind| {
            transformations
                .iter()
                .filter(|transformation| transformation.kind == kind)
                .count() as u64
        };
        if count(ReasoningTransformationKind::Dropped) > 0 {
            // What the provider said of each block it dropped, so the
            // transcript can say why.
            let dropped = transformations
                .iter()
                .filter(|transformation| {
                    transformation.kind == ReasoningTransformationKind::Dropped
                })
                .take(cookie_agent_protocol::DroppedReasoning::MAX)
                .map(|transformation| cookie_agent_protocol::DroppedReasoning {
                    path: transformation.path.clone(),
                    reason: transformation.reason.clone(),
                })
                .collect();
            self.cut_native_replay(
                session,
                run,
                cookie_agent_protocol::ReplayCutCause::ProviderDropped,
                dropped,
            )
            .await?;
        }
        let allowed = count(ReasoningTransformationKind::MismatchAllowed);
        if allowed > 0 {
            self.append(
                session,
                Some(run),
                event_origin("engine:model-loop"),
                Event::Diagnostic {
                    source: cookie_agent_protocol::DiagnosticSource::engine("model-loop")
                        .expect("static diagnostic source is valid"),
                    kind: cookie_agent_protocol::DiagnosticKind::new("reasoning_prefix_drift")
                        .expect("static diagnostic kind is valid"),
                    message: "The provider let through earlier reasoning whose conversation \
                              changed since it was made; an account that enforces the check \
                              would have refused it."
                        .to_owned(),
                    count: (allowed > 1).then_some(allowed),
                    detail: None,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Stops replaying the reasoning of every turn committed so far: the
    /// provider refused or dropped a replayed reasoning block whose request
    /// prefix changed, or the engine found that it changed before sending
    /// (`docs/site/specs/frozen-context.md`, section 4).
    async fn cut_native_replay(
        &self,
        session: SessionId,
        run: RunId,
        cause: cookie_agent_protocol::ReplayCutCause,
        dropped: Vec<cookie_agent_protocol::DroppedReasoning>,
    ) -> Result<(), EngineError> {
        let through_seq = self
            .inner
            .store
            .log(session)?
            .last_event()
            .map_or(0, |event| event.seq);
        if through_seq == 0 {
            return Ok(());
        }
        self.append(
            session,
            Some(run),
            event_origin("engine:model-loop"),
            Event::NativeReplayCut {
                through_seq,
                cause,
                dropped,
            },
        )
        .await
    }

    pub(super) async fn sleep_before_model_retry(&self, delay: std::time::Duration) {
        #[cfg(test)]
        if self
            .inner
            .test_hooks
            .model_retry_sleep_hook
            .sleep(delay)
            .await
        {
            return;
        }
        tokio::time::sleep(delay).await;
    }
}

struct ToolOutputPublication {
    engine: Engine,
    call_id: ToolCallId,
}

impl Drop for ToolOutputPublication {
    fn drop(&mut self) {
        // A call refused before it ran never finalized the hub its start
        // declared: it ends here, kept for a late reader like any other.
        let hub = self
            .engine
            .inner
            .output
            .hubs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&self.call_id)
            .cloned();
        if let Some(hub) = hub {
            self.engine.finalize_output_hub(self.call_id, &hub);
        }
        if let Some(capture) = self
            .engine
            .inner
            .output
            .captures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.call_id)
        {
            capture.release_publication();
        }
    }
}

/// Recently recorded discard reasons, scoped to one run. Equivalent reasons
/// at different history indices share a single warning for that model.
#[derive(Default)]
pub(super) struct ReplayWarningAudit(
    std::collections::VecDeque<(
        cookie_agent_protocol::ResolvedModelRef,
        cookie_agent_protocol::ReplayDisposition,
    )>,
);

impl ReplayWarningAudit {
    const WARNINGS_PER_ATTEMPT: usize = 16;
    const RECENT_WARNINGS: usize = 64;

    fn new_warnings(
        &self,
        model: &cookie_agent_protocol::ResolvedModelRef,
        candidates: impl Iterator<Item = cookie_agent_protocol::ReplayDecision>,
    ) -> Vec<cookie_agent_protocol::ReplayDecision> {
        let mut warnings: Vec<cookie_agent_protocol::ReplayDecision> = Vec::new();
        for decision in candidates {
            if self
                .0
                .iter()
                .any(|(seen_model, seen)| seen_model == model && seen == &decision.disposition)
                || warnings
                    .iter()
                    .any(|warning| warning.disposition == decision.disposition)
            {
                continue;
            }
            warnings.push(decision);
            if warnings.len() == Self::WARNINGS_PER_ATTEMPT {
                break;
            }
        }
        warnings.sort_by_key(|warning| warning.history_index);
        warnings
    }

    fn remember(
        &mut self,
        model: cookie_agent_protocol::ResolvedModelRef,
        warnings: Vec<cookie_agent_protocol::ReplayDisposition>,
    ) {
        for warning in warnings {
            if self.0.len() == Self::RECENT_WARNINGS {
                self.0.pop_front();
            }
            self.0.push_back((model.clone(), warning));
        }
    }
}

pub(super) fn is_overload_retry(error: &ModelError) -> bool {
    error.kind == oven_sdk::ModelErrorKind::Overload
        || (error.retryable && matches!(error.diagnostics.http_status, Some(429 | 503)))
}

/// Whether a run of `policy` loads `AGENTS.md`: its agent's `agent_md`
/// frontmatter, else `[agent_md] enabled`.
pub(super) fn run_policy_agent_md(
    policy: &crate::policy::FrozenRunPolicy,
    runtime: &cookie_agent_config::EngineConfig,
) -> bool {
    policy
        .registry
        .get(&policy.agent.agent)
        .and_then(|agent| agent.document.frontmatter.agent_md)
        .unwrap_or(runtime.agent_md.enabled)
}

fn fingerprints_of(
    history: &[oven_sdk::HistoryTurn],
    tools: &[oven_sdk::ToolDefinition],
) -> Result<crate::prefix_fingerprint::PrefixFingerprints, EngineError> {
    crate::prefix_fingerprint::prefix_fingerprints(history, tools)
        .map_err(|error| EngineError::from(ModelError::invalid_request(error.to_string())))
}

/// Why the reasoning `history` would replay is cut before the request, when
/// it is ([`stale_reasoning_cause`]); a prefix that changed only by the
/// images removed from it (`untrimmed` is the history before) says
/// `media_trimmed` (`docs/site/specs/image-limits.md`).
fn reasoning_cut_cause(
    history: &[oven_sdk::HistoryTurn],
    untrimmed: Option<&[oven_sdk::HistoryTurn]>,
    assistant_prefixes: &[crate::model_history::AssistantPrefix],
    fingerprints: &crate::prefix_fingerprint::PrefixFingerprints,
    tools: &[oven_sdk::ToolDefinition],
    events: &[Arc<cookie_agent_protocol::StoredEvent>],
) -> Result<Option<cookie_agent_protocol::ReplayCutCause>, EngineError> {
    use cookie_agent_protocol::ReplayCutCause;
    let Some(cause) = stale_reasoning_cause(history, assistant_prefixes, fingerprints, events)
    else {
        return Ok(None);
    };
    Ok(Some(match untrimmed {
        Some(untrimmed)
            if cause == ReplayCutCause::PrefixChanged
                && stale_reasoning_cause(
                    untrimmed,
                    assistant_prefixes,
                    &fingerprints_of(untrimmed, tools)?,
                    events,
                )
                .is_none() =>
        {
            ReplayCutCause::MediaTrimmed
        }
        _ => cause,
    }))
}

/// Why the reasoning a request would replay went stale, when it did: a
/// replayed turn's recorded prefix differs from the request's prefix before
/// it. A turn recorded before fingerprints existed is not judged.
fn stale_reasoning_cause(
    history: &[oven_sdk::HistoryTurn],
    assistant_prefixes: &[crate::model_history::AssistantPrefix],
    fingerprints: &crate::prefix_fingerprint::PrefixFingerprints,
    events: &[Arc<cookie_agent_protocol::StoredEvent>],
) -> Option<cookie_agent_protocol::ReplayCutCause> {
    let earliest_stale = history
        .iter()
        .filter(|turn| matches!(turn, oven_sdk::HistoryTurn::Assistant(_)))
        .zip(assistant_prefixes)
        .zip(&fingerprints.assistant)
        .filter(|((turn, _), _)| crate::prefix_fingerprint::carries_reasoning(turn))
        .filter_map(|((_, recorded), now)| {
            recorded
                .fingerprint
                .as_ref()
                .is_some_and(|recorded| recorded != now)
                .then_some(recorded.seq)
        })
        .min()?;
    let since = |matches: fn(&Event) -> bool| {
        events
            .iter()
            .any(|event| event.seq > earliest_stale && matches(&event.payload))
    };
    Some(
        if since(|event| matches!(event, Event::ContextCheckpointCommitted { .. })) {
            cookie_agent_protocol::ReplayCutCause::Compaction
        } else if since(|event| matches!(event, Event::ContextRefreshed { .. })) {
            cookie_agent_protocol::ReplayCutCause::Refreshed
        } else {
            cookie_agent_protocol::ReplayCutCause::PrefixChanged
        },
    )
}

/// How many times one entry's attempt is sent again with fewer images after
/// a refusal for them (`docs/site/specs/image-limits.md`).
const MAX_IMAGE_RETRIES: u32 = 3;

/// Whether a model refused a replayed reasoning block because the request
/// before it changed since the block was made (`ReasoningBinding::Prefix`;
/// `docs/site/specs/thinking-replay-recovery.md`). The adapter classifies the
/// refusal; a signature that failed to verify on its own is not one.
pub(super) fn is_thinking_binding_mismatch(error: &ModelError) -> bool {
    error.kind == oven_sdk::ModelErrorKind::ReasoningPrefixMismatch
}

pub(super) fn retry_budget_allows(configured_retries: i64, retries_completed: u32) -> bool {
    configured_retries < 0 || u64::from(retries_completed) < configured_retries as u64
}

pub(super) fn model_retry_delay(
    retry_ordinal: u32,
    retry_after: Option<std::time::Duration>,
    jitter_basis: u64,
    backoff_ceiling: std::time::Duration,
) -> std::time::Duration {
    model_retry_backoff(backoff_ceiling)
        .with_jitter(cookie_agent_identity::Jitter::Scale {
            low: 750,
            high: 1_250,
        })
        .jittered(retry_ordinal, jitter_basis)
        .max(retry_after.unwrap_or_default())
}

/// Model retries wait 1 s, doubling per retry, up to the configured ceiling.
fn model_retry_backoff(ceiling: std::time::Duration) -> cookie_agent_identity::Backoff {
    cookie_agent_identity::Backoff::new(std::time::Duration::from_secs(1), ceiling)
}

pub(super) fn exponential_retry_delay(
    retry_ordinal: u32,
    ceiling: std::time::Duration,
) -> std::time::Duration {
    model_retry_backoff(ceiling).delay(retry_ordinal)
}

/// SHA-256 of the request's JSON form, streamed into the hasher without
/// materializing the serialized bytes. It fills only
/// `ModelRequestPrepared.prompt_fingerprint`, which nothing reads and which
/// goes at the next major version (compatibility-v1 spec, section 3.4).
fn request_fingerprint(request: &ModelRequest) -> Result<Sha256Digest, EngineError> {
    use sha2::Digest as _;
    struct HashWriter(sha2::Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0.update(buffer);
            Ok(buffer.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(sha2::Sha256::new());
    serde_json::to_writer(&mut writer, request)
        .map_err(|error| EngineError::from(ModelError::invalid_request(error.to_string())))?;
    let hex = writer
        .0
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    Ok(Sha256Digest::new(hex).expect("SHA-256 hex digest is well-formed"))
}

fn extension_model_params(
    request: &ModelRequest,
) -> cookie_agent_protocol::ExtensionModelParamsAdjustments {
    cookie_agent_protocol::ExtensionModelParamsAdjustments {
        max_tokens: request.inference.max_output_tokens,
        temperature: request.inference.temperature,
        top_p: request.inference.top_p,
    }
}

fn apply_model_params(
    request: &mut ModelRequest,
    adjustments: cookie_agent_protocol::ExtensionModelParamsAdjustments,
) {
    if let Some(max_tokens) = adjustments.max_tokens {
        request.inference.max_output_tokens = Some(max_tokens);
    }
    if let Some(temperature) = adjustments.temperature {
        request.inference.temperature = Some(temperature);
    }
    if let Some(top_p) = adjustments.top_p {
        request.inference.top_p = Some(top_p);
    }
}

/// What the plugins' `agent_before_start` hooks made of a run's system
/// prompt: whether one replaced it, and the messages they injected.
#[derive(Default)]
pub(super) struct AgentPromptHooks {
    pub(super) replaced: bool,
    pub(super) injected: Vec<cookie_agent_protocol::ExtensionInjectedMessage>,
}

impl Engine {
    /// Runs the plugins' `agent_before_start` hooks on `policy`'s composed
    /// prompt, as a run's admission does and a checkpoint inside a run does
    /// again (`docs/site/specs/forever-sessions.md` section 5.2): each may
    /// append to it or replace it, and inject a message. `input` is the user
    /// content that starts the run, `None` for a producer's message or a
    /// checkpoint. A hook that fails with `on_error = block` fails the call.
    pub(super) async fn agent_prompt_hooks(
        &self,
        session: SessionId,
        policy: &mut FrozenRunPolicy,
        input: Option<cookie_agent_protocol::UserContent>,
    ) -> Result<AgentPromptHooks, EngineError> {
        let context_id = crate::plugin::plugin_context_id();
        let mut prompt_replaced = false;
        let mut injected_messages = Vec::new();
        for hooked in self
            .inner
            .plugins
            .interception_plugins(ExtensionInterceptionHook::AgentBeforeStart)
        {
            let plugin = hooked.name.clone();
            let result = self
                .inner
                .plugins
                .intercept_named::<_, cookie_agent_protocol::ExtensionAgentBeforeStartResult>(
                    &plugin,
                    cookie_agent_protocol::PLUGIN_INTERCEPT_AGENT_BEFORE_START_METHOD,
                    &ExtensionAgentBeforeStartParams {
                        session_id: session,
                        context_id: context_id.clone(),
                        agent_path: policy.agent.agent.to_string(),
                        prompt_context: cookie_agent_protocol::ExtensionPromptContext {
                            input: input.clone(),
                            system_prompt: policy.agent.composed_prompt.clone(),
                            injected_messages: injected_messages.clone(),
                        },
                    },
                    Some(session),
                    Some(&context_id),
                )
                .await;
            match result {
                Ok(result) => {
                    if let Some(replacement) = result
                        .replace_system_prompt
                        .filter(|value| !value.is_empty())
                    {
                        if replacement.len() > 128 * 1024 {
                            self.record_plugin_diagnostic(
                                session,
                                plugin.clone(),
                                PluginDiagnosticKind::InvalidModification,
                                "plugin replacement system prompt exceeds the byte limit".into(),
                            );
                        } else {
                            // The blocks are no longer where they were.
                            policy.prompt_blocks.clear();
                            prompt_replaced = true;
                            policy.agent.composed_prompt = replacement;
                            policy.agent.prompt_fingerprint =
                                Sha256Digest::of_bytes(policy.agent.composed_prompt.as_bytes());
                        }
                    }
                    if let Some(addendum) = result
                        .append_to_system_prompt
                        .filter(|value| !value.is_empty())
                    {
                        if policy.agent.composed_prompt.len()
                            + PROMPT_BLOCK_SEPARATOR.len()
                            + addendum.len()
                            > 128 * 1024
                        {
                            self.record_plugin_diagnostic(
                                session,
                                plugin.clone(),
                                PluginDiagnosticKind::InvalidModification,
                                "plugin agent addendum exceeds the system prompt byte limit".into(),
                            );
                        } else {
                            push_prompt_block(&mut policy.agent.composed_prompt, &addendum);
                            policy.agent.prompt_fingerprint =
                                Sha256Digest::of_bytes(policy.agent.composed_prompt.as_bytes());
                        }
                    }
                    if let Some(message) = result.inject_message {
                        if message.content.trim().is_empty()
                            || message.role == cookie_agent_protocol::ExtensionMessageRole::Tool
                        {
                            self.record_plugin_diagnostic(
                                session,
                                plugin,
                                PluginDiagnosticKind::InvalidModification,
                                "plugin injected an empty or unsupported tool-role message".into(),
                            );
                        } else {
                            injected_messages.push(message);
                        }
                    }
                }
                Err(error) => {
                    if let Some(failure) = self.hook_failed(
                        session,
                        &hooked,
                        ExtensionInterceptionHook::AgentBeforeStart,
                        error,
                    ) {
                        return Err(EngineError::PluginHookFailed(failure));
                    }
                }
            }
        }
        Ok(AgentPromptHooks {
            replaced: prompt_replaced,
            injected: injected_messages,
        })
    }

    /// Starts the new tool round a checkpoint begins when one committed
    /// since `tools` were published, after `tools_checkpoint`
    /// (`docs/site/specs/forever-sessions.md` section 5.2): the tools are
    /// published afresh into `tools`, with the deferred tools behind
    /// `tool_search` and `tool_call` when `forced_call` (a retry after the
    /// model refused deferred tools), what that announces is recorded, and
    /// the log's model context, which now holds it, is returned. `None` when
    /// no checkpoint committed since.
    #[allow(clippy::too_many_arguments)]
    async fn tools_after_checkpoint(
        &self,
        session: SessionId,
        run: RunId,
        policy: &FrozenRunPolicy,
        tools_checkpoint: &mut u64,
        tools: &mut Vec<ToolDefinition>,
        forced_call: bool,
    ) -> Result<Option<crate::events::EventSnapshot>, EngineError> {
        let checkpoint = self.inner.store.log(session)?.latest_checkpoint_seq();
        if checkpoint <= *tools_checkpoint {
            return Ok(None);
        }
        *tools_checkpoint = checkpoint;
        let mut published = if forced_call {
            self.published_tool_definitions_in(session, policy, DeferralMode::Call)?
        } else {
            self.published_tool_definitions(session, policy)?
        };
        for payload in std::mem::take(&mut published.pending) {
            self.append(
                session,
                Some(run),
                event_origin("engine:deferred-tools"),
                payload,
            )
            .await?;
        }
        *tools = published.definitions;
        Ok(Some(self.inner.store.log(session)?.model_context_events()?))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use oven_sdk::{ModelError, ModelErrorKind};

    use cookie_agent_protocol::{ReplayDecision, ReplayDisposition, ResolvedModelRef};

    use super::{ReplayWarningAudit, is_overload_retry, model_retry_delay, retry_budget_allows};

    fn model(name: &str) -> ResolvedModelRef {
        crate::model_history::wire_model(&crate::test_support::model_binding_named(name))
    }

    /// A system prompt, a user message with an image, a reply with
    /// reasoning, and the next user message.
    fn history_with(image: oven_sdk::InputPart) -> Vec<oven_sdk::HistoryTurn> {
        use oven_sdk::{
            AssistantMessage, AssistantPart, CompletedTurn, Finish, FinishReason, HistoryTurn,
            InputPart, ReasoningPart, SystemMessage, SystemPart, TextPart, UserMessage,
        };
        vec![
            HistoryTurn::system(SystemMessage::new(vec![SystemPart::Text(TextPart::new(
                "s",
            ))])),
            HistoryTurn::user(UserMessage::new(vec![
                InputPart::Text(TextPart::new("look")),
                image,
            ])),
            HistoryTurn::assistant(CompletedTurn::new(
                AssistantMessage::new(vec![AssistantPart::Reasoning(ReasoningPart::new("think"))]),
                Finish::new(oven_sdk::Usage::default(), FinishReason::Stop),
            )),
            HistoryTurn::user(UserMessage::new(vec![InputPart::Text(TextPart::new(
                "next",
            ))])),
        ]
    }

    #[test]
    fn a_prefix_changed_only_by_removed_images_is_cut_as_media_trimmed() {
        use cookie_agent_protocol::ReplayCutCause;
        let untrimmed = history_with(oven_sdk::InputPart::File(oven_sdk::FilePart::image(
            "image/png",
            oven_sdk::FileSource::Bytes(bytes::Bytes::from_static(b"png")),
        )));
        let trimmed = history_with(oven_sdk::InputPart::Text(oven_sdk::TextPart::new(
            "[image removed]",
        )));
        // The reply was made after the image.
        let recorded = super::fingerprints_of(&untrimmed, &[]).unwrap();
        let prefixes = [crate::model_history::AssistantPrefix {
            seq: 7,
            fingerprint: Some(recorded.assistant[0].clone()),
        }];
        let now = super::fingerprints_of(&trimmed, &[]).unwrap();
        let cause = |untrimmed: Option<&[oven_sdk::HistoryTurn]>| {
            super::reasoning_cut_cause(&trimmed, untrimmed, &prefixes, &now, &[], &[]).unwrap()
        };
        assert_eq!(cause(Some(&untrimmed)), Some(ReplayCutCause::MediaTrimmed));
        // Without a removal to blame, it is a change of the prefix.
        assert_eq!(cause(None), Some(ReplayCutCause::PrefixChanged));
        // The reply was made before something else changed: the removal is
        // not the cause.
        let other = history_with(oven_sdk::InputPart::Text(oven_sdk::TextPart::new("other")));
        assert_eq!(cause(Some(&other)), Some(ReplayCutCause::PrefixChanged));
        // An unchanged prefix is not cut.
        let unchanged = [crate::model_history::AssistantPrefix {
            seq: 7,
            fingerprint: Some(now.assistant[0].clone()),
        }];
        assert_eq!(
            super::reasoning_cut_cause(&trimmed, Some(&untrimmed), &unchanged, &now, &[], &[])
                .unwrap(),
            None
        );
    }

    #[test]
    fn replay_warning_audit_is_bounded_and_deduplicates_by_model_and_reason() {
        let mut audit = ReplayWarningAudit::default();
        let first = model("fallback-zero");
        let warnings = (0..20).map(|index| ReplayDecision {
            history_index: index,
            disposition: ReplayDisposition::DiscardedInvalidPayload {
                reason: cookie_agent_protocol::SafeErrorMessage::new(format!(
                    "reason {}",
                    index / 2
                ))
                .unwrap(),
            },
        });
        let recorded = audit.new_warnings(&first, warnings.clone());
        assert_eq!(recorded.len(), 10);
        audit.remember(
            first.clone(),
            recorded.into_iter().map(|d| d.disposition).collect(),
        );
        assert!(audit.new_warnings(&first, warnings.clone()).is_empty());
        assert_eq!(
            audit.new_warnings(&model("fallback-one"), warnings).len(),
            10
        );
        let too_many = (0..5000).map(|index| ReplayDecision {
            history_index: index,
            disposition: ReplayDisposition::DiscardedInvalidPayload {
                reason: cookie_agent_protocol::SafeErrorMessage::new(format!(
                    "another reason {index}"
                ))
                .unwrap(),
            },
        });
        assert_eq!(
            audit.new_warnings(&first, too_many).len(),
            ReplayWarningAudit::WARNINGS_PER_ATTEMPT
        );
    }

    #[test]
    fn retry_budget_counts_retries_after_the_first_attempt() {
        assert!(!retry_budget_allows(0, 0));
        assert!(retry_budget_allows(3, 0));
        assert!(retry_budget_allows(3, 2));
        assert!(!retry_budget_allows(3, 3));
        assert!(retry_budget_allows(-1, u32::MAX));
    }

    #[test]
    fn overload_retry_classification_is_limited_to_overload_and_retryable_429_503() {
        assert!(is_overload_retry(&ModelError::new(
            ModelErrorKind::Overload,
            "overloaded",
        )));
        assert!(is_overload_retry(
            &ModelError::rate_limited("rate limited").with_http_status(429)
        ));
        assert!(is_overload_retry(
            &ModelError::provider("unavailable")
                .with_retryable(true)
                .with_http_status(503)
        ));
        assert!(!is_overload_retry(
            &ModelError::new(ModelErrorKind::Quota, "quota").with_http_status(429)
        ));
        assert!(!is_overload_retry(
            &ModelError::provider("server error")
                .with_retryable(true)
                .with_http_status(500)
        ));
    }

    #[test]
    fn model_retry_delay_has_jitter_bounds_and_uncapped_retry_after() {
        let ceiling = Duration::from_secs(60);
        assert_eq!(
            model_retry_delay(0, None, 0, ceiling),
            Duration::from_millis(750)
        );
        assert_eq!(
            model_retry_delay(0, None, 500, ceiling),
            Duration::from_millis(1250)
        );
        assert_eq!(
            model_retry_delay(1, None, 0, ceiling),
            Duration::from_millis(1500)
        );
        assert_eq!(
            model_retry_delay(1, None, 500, ceiling),
            Duration::from_millis(2500)
        );
        assert_eq!(
            model_retry_delay(63, None, 500, ceiling),
            Duration::from_secs(60)
        );
        assert_eq!(
            model_retry_delay(1, None, 500, Duration::from_millis(1200)),
            Duration::from_millis(1200)
        );
        assert_eq!(
            model_retry_delay(0, None, 0, Duration::from_millis(1)),
            Duration::from_millis(1)
        );
        assert_eq!(
            model_retry_delay(0, Some(Duration::from_secs(10)), 0, Duration::from_secs(2),),
            Duration::from_secs(10)
        );
        assert_eq!(
            model_retry_delay(0, Some(Duration::from_millis(500)), 0, ceiling),
            Duration::from_millis(750)
        );
        assert_eq!(
            model_retry_delay(0, Some(Duration::from_secs(600)), 0, ceiling),
            Duration::from_secs(600)
        );
    }
}

#[cfg(test)]
mod fingerprint_tests {
    use cookie_agent_protocol::Sha256Digest;
    use oven_sdk::{HistoryTurn, InputPart, Request as ModelRequest, TextPart, UserMessage};

    #[test]
    fn streamed_request_fingerprint_matches_hash_of_serialized_bytes() {
        let request = ModelRequest::new(vec![HistoryTurn::user(UserMessage::new(vec![
            InputPart::Text(TextPart::new("hello \"world\" \u{1F600}".repeat(5_000))),
        ]))]);
        assert_eq!(
            super::request_fingerprint(&request).unwrap(),
            Sha256Digest::of_bytes(&serde_json::to_vec(&request).unwrap())
        );
    }
}
