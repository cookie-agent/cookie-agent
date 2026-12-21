use std::sync::{Arc, atomic::Ordering};

use cookie_agent_protocol::{
    AgentId, AgentMode, FrozenInternalAgentDefinition, FrozenInternalAgentFallback,
    InternalAgentBackend, InternalAgentFailure, InternalAgentInvocationId, InternalAgentKind,
    InternalAgentRunId, RunId, SafeInternalAgentCall, SafeInternalAgentResult, SessionId,
    Sha256Digest,
};
use oven_sdk::{ModelError, Request as ModelRequest, ToolDefinition};

use super::{
    ActiveRun, Engine, EngineError, Event, PublishedRuntime, UNAVAILABLE_BUILTIN_REVISION,
    helpers::{safe_code, safe_display, safe_error},
};
use crate::{
    model_bridge::{AbortBridge, TurnAccumulator},
    model_history::wire_model,
    model_policy::summary as model_error_summary,
    policy::{self, FrozenRunPolicy},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub(crate) struct FrozenInternalAgentPolicy {
    pub(crate) agent: cookie_agent_protocol::AgentSnapshot,
    pub(crate) models: Vec<cookie_agent_protocol::FrozenModelBinding>,
    pub(crate) runtime: Option<Arc<PublishedRuntime>>,
    pub(crate) limits: InternalAgentLimits,
    pub(crate) cache_strategies: Vec<Option<cookie_agent_models::adapters::CacheStrategyConfig>>,
}

impl FrozenInternalAgentPolicy {
    pub(crate) fn cache_strategy(
        &self,
        binding: &cookie_agent_protocol::FrozenModelBinding,
        session: SessionId,
    ) -> Option<cookie_agent_models::adapters::CacheStrategyConfig> {
        let index = self
            .models
            .iter()
            .position(|candidate| candidate == binding)?;
        let mut strategy = self.cache_strategies.get(index)?.clone()?;
        if let cookie_agent_models::adapters::CacheStrategyConfig::OpenAi(config) = &mut strategy
            && let Some(key) = &mut config.prompt_cache_key
        {
            *key = key.replace("${session_id}", &session.to_string());
        }
        Some(strategy)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct InternalAgentLimits {
    /// The internal agent document's own cap. `0` means the document declares no
    /// cap and the agent inherits `inherited_max_output_tokens`.
    pub(crate) max_output_tokens: u64,
    /// The owner run's document cap, carried down so a capless internal agent
    /// inherits it. `0` means the owner run declares no cap either.
    pub(crate) inherited_max_output_tokens: u64,
    pub(crate) timeout_ms: u64,
}

pub(crate) struct InternalAgentTextResult {
    pub(crate) invocation_id: InternalAgentInvocationId,
    pub(crate) internal_run_id: InternalAgentRunId,
    pub(crate) text: String,
    pub(crate) permission_rule: Option<super::approval::reviewer_rule::Proposal>,
    /// The input tokens the provider reported for the request that answered.
    pub(crate) input_tokens: Option<u64>,
}

pub(crate) struct InternalAgentHistoryInput {
    pub(crate) accept_permission_rule: bool,
    pub(crate) history: Vec<oven_sdk::HistoryTurn>,
    pub(crate) summary_source: String,
    pub(crate) tools: Vec<ToolDefinition>,
    pub(crate) reject_non_text: bool,
    /// Whether a reply is usable. One it refuses fails like a model error:
    /// the next model is tried, and the failure records the reply.
    pub(crate) accept: Option<fn(&str) -> bool>,
    /// A model that finds the input over its context ends the run with a
    /// `ContextLength` error instead of falling back, so the caller can shrink
    /// the input and try again.
    pub(crate) stop_on_context_length: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct InternalAgentExecution<'a> {
    pub(crate) cancellation: &'a CancellationToken,
    pub(crate) actor_direct: bool,
}

const DEFAULT_INTERNAL_TIMEOUT_MS: u64 = 30_000;

impl Engine {
    pub(super) async fn run_internal_history_agent(
        &self,
        session: SessionId,
        parent_run: Option<RunId>,
        kind: InternalAgentKind,
        policy: &FrozenInternalAgentPolicy,
        mut input: InternalAgentHistoryInput,
        execution: InternalAgentExecution<'_>,
    ) -> Result<InternalAgentTextResult, EngineError> {
        let name = match kind {
            InternalAgentKind::Approval => "approval",
            InternalAgentKind::ContextCompaction => "context_compaction",
            InternalAgentKind::SessionTitle => "session_title",
        };
        let policy = policy.clone();
        if kind == InternalAgentKind::ContextCompaction {
            project_internal_history(&mut input.history);
        }
        let timeout_ms = internal_timeout_ms(policy.limits.timeout_ms);
        // Compaction can take a while; its summary streams live so clients
        // can show what the session is doing.
        let delta_run = parent_run.filter(|_| kind == InternalAgentKind::ContextCompaction);
        let mut only_context_failures = !policy.models.is_empty();
        // Every model refused replayed reasoning bound to another prefix:
        // the caller may try again without it.
        let mut binding_failure = None::<ModelError>;
        let mut only_binding_failures = !policy.models.is_empty();
        let invocation_id = InternalAgentInvocationId::new_v7();
        let internal_run_id = InternalAgentRunId::new_v7();
        let call = SafeInternalAgentCall {
            name: safe_code(name),
            input_summary: safe_display(&format!(
                "bounded {name} input ({} bytes)",
                input.summary_source.len()
            )),
            input_digest: Sha256Digest::of_bytes(input.summary_source.as_bytes()),
        };
        let mut previous_backend = None;
        let mut stopped_on_context = false;
        let mut last_failure = InternalAgentFailure {
            code: safe_code("agent_unavailable"),
            message: safe_error("no frozen internal model is available"),
            retryable: false,
            model_error: None,
        };
        for (index, binding) in policy.models.iter().enumerate() {
            let backend = InternalAgentBackend::Model {
                resolved_model: wire_model(binding),
            };
            if index == 0 {
                self.append_internal_agent_event(
                    session,
                    parent_run,
                    Event::InternalAgentStarted {
                        invocation_id,
                        internal_run_id,
                        kind,
                        backend: backend.clone(),
                        call: call.clone(),
                    },
                    execution.actor_direct,
                )
                .await?;
            } else if let Some(from) = previous_backend.take() {
                self.append_internal_agent_event(
                    session,
                    parent_run,
                    Event::InternalAgentFallback {
                        invocation_id,
                        internal_run_id,
                        kind,
                        from,
                        to: backend.clone(),
                        failure: last_failure.clone(),
                        attempts: index as u32,
                    },
                    execution.actor_direct,
                )
                .await?;
            }
            let runtime = policy
                .runtime
                .as_ref()
                .ok_or(EngineError::NoRunnableModel)?;
            let model = policy::resolve_model(binding, runtime)?;
            let max_output_tokens = internal_agent_output_limit(binding, &policy);
            let cache_strategy = policy.cache_strategy(binding, session);
            let tools_available = binding
                .descriptor
                .capabilities
                .features
                .contains(oven_sdk::Capability::TOOL_CALLING);
            // `limits.timeout_ms` bounds each model's attempts together,
            // retries and their waits included, so retrying never makes an
            // internal agent slower than its document allows per model.
            let deadline =
                tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
            let mut standard_retries = 0_u32;
            let mut overload_retries = 0_u32;
            let result = loop {
                let request = internal_model_request(
                    input.history.clone(),
                    if tools_available {
                        input.tools.clone()
                    } else {
                        Vec::new()
                    },
                    max_output_tokens,
                )
                .with_header_context(self.model_header_context(session)?);
                let request =
                    model.prepare_request_with_cache_strategy(request, cache_strategy.as_ref());
                let abort = AbortBridge::new(execution.cancellation.child_token());
                let call_future = async {
                    let mut stream = model.model().stream(request, abort.signal()).await?.stream;
                    let mut accumulator = TurnAccumulator::default();
                    while let Some(part) = futures_util::StreamExt::next(&mut stream).await {
                        let effect = accumulator.push(part?).map_err(|error| *error)?;
                        if let (Some(run), Some(text)) = (delta_run, effect.text_delta) {
                            self.publish_transient(
                                session,
                                run,
                                Event::InternalAgentTextDelta {
                                    invocation_id,
                                    text,
                                },
                            );
                        }
                    }
                    accumulator.finish().map_err(|error| *error)
                };
                let result = tokio::select! {
                    result = tokio::time::timeout_at(deadline, call_future) => match result {
                        Ok(result) => result,
                        Err(_) => {
                            abort.abort();
                            Err(ModelError::timeout(internal_timeout_message(timeout_ms)))
                        },
                    },
                    _ = execution.cancellation.cancelled() => {
                        abort.abort();
                        Err(ModelError::abort("internal agent was cancelled"))
                    }
                };
                if execution.cancellation.is_cancelled() {
                    abort.abort();
                    break result;
                }
                let Err(error) = &result else {
                    break result;
                };
                // A transient failure is retried on the same model, as a
                // model turn is (`[model_retry]`), while the model's
                // deadline leaves room for the wait.
                let retries = if super::model_loop::is_overload_retry(error) {
                    &mut overload_retries
                } else {
                    &mut standard_retries
                };
                let Some(delay) = internal_retry_delay(
                    error,
                    *retries,
                    deadline.saturating_duration_since(tokio::time::Instant::now()),
                    &self.inner.config.load().runtime.model_retry,
                    (internal_run_id.0.as_u128() as u64).wrapping_add(index as u64),
                ) else {
                    break result;
                };
                tokio::select! {
                    _ = self.sleep_before_model_retry(delay) => {}
                    _ = execution.cancellation.cancelled() => {
                        break Err(ModelError::abort("internal agent was cancelled"));
                    }
                }
                *retries += 1;
            };
            // A completed request counts even if the parent cancels or the
            // utility's caller rejects its output.
            let result = result.map(|completed| {
                let usage = crate::model_history::persist_usage(
                    completed.finish.usage.clone(),
                    &completed.message.content,
                );
                let resolved_model = wire_model(binding);
                let estimated_cost_pico_usd = crate::usage::estimated_cost_pico_usd(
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
                    estimated_cost_pico_usd,
                );
                (completed, resolved_model, usage, estimated_cost_pico_usd)
            });
            if execution.cancellation.is_cancelled() {
                self.append_internal_agent_event(
                    session,
                    parent_run,
                    Event::internal_agent_finished(
                        invocation_id,
                        internal_run_id,
                        kind,
                        cookie_agent_protocol::InternalAgentOutcome::Cancelled {
                            reason: Some(safe_error("parent run cancelled")),
                        },
                    ),
                    execution.actor_direct,
                )
                .await?;
                return Err(ModelError::abort("internal agent was cancelled").into());
            }
            match result {
                Ok((completed, resolved_model, usage, estimated_cost_pico_usd)) => {
                    let input_tokens = usage.input_tokens;
                    self.append_internal_agent_event(
                        session,
                        parent_run,
                        Event::InternalAgentUsageRecorded {
                            internal_run_id,
                            kind,
                            agent_id: policy.agent.agent.clone(),
                            resolved_model,
                            usage,
                            estimated_cost_pico_usd,
                        },
                        execution.actor_direct,
                    )
                    .await?;
                    let proposal = (kind == InternalAgentKind::Approval
                        && tools_available
                        && input.accept_permission_rule)
                        .then(|| {
                            super::approval::reviewer_rule::Proposal::parse(
                                &completed.message.content,
                            )
                        })
                        .flatten();
                    if proposal.is_none()
                        && let Some((code, message)) = rejected_internal_output(
                            &completed.message.content,
                            input.reject_non_text,
                        )
                    {
                        only_context_failures = false;
                        last_failure = InternalAgentFailure {
                            code: safe_code(code),
                            message: safe_error(message),
                            retryable: false,
                            model_error: None,
                        };
                        previous_backend = Some(backend);
                        continue;
                    }
                    let output = if let Some(proposal) = &proposal {
                        proposal.verdict_json()
                    } else {
                        completed
                            .message
                            .content
                            .iter()
                            .filter_map(|part| match part {
                                oven_sdk::AssistantPart::Text(text) => Some(text.text.as_str()),
                                _ => None,
                            })
                            .collect::<String>()
                    };
                    let output_exceeds_document_limit = max_output_tokens.is_some_and(|limit| {
                        output.len()
                            > usize::try_from(limit)
                                .unwrap_or(usize::MAX)
                                .saturating_mul(4)
                    });
                    if output_exceeds_document_limit {
                        only_context_failures = false;
                        last_failure = InternalAgentFailure {
                            code: safe_code("output_too_large"),
                            message: safe_error("internal agent output exceeded its hard bound"),
                            retryable: false,
                            model_error: None,
                        };
                        previous_backend = Some(backend);
                        continue;
                    }
                    if input.accept.is_some_and(|accept| !accept(&output)) {
                        only_context_failures = false;
                        last_failure = InternalAgentFailure {
                            code: safe_code("unreadable_output"),
                            message: safe_error(&format!(
                                "internal agent reply could not be read: {output}"
                            )),
                            retryable: false,
                            model_error: None,
                        };
                        previous_backend = Some(backend);
                        continue;
                    }
                    self.append_internal_agent_event(
                        session,
                        parent_run,
                        Event::internal_agent_finished(
                            invocation_id,
                            internal_run_id,
                            kind,
                            cookie_agent_protocol::InternalAgentOutcome::Completed {
                                result: SafeInternalAgentResult {
                                    output_summary: safe_display(&format!(
                                        "validated {name} output ({} bytes)",
                                        output.len()
                                    )),
                                    output_digest: Sha256Digest::of_bytes(output.as_bytes()),
                                },
                            },
                        ),
                        execution.actor_direct,
                    )
                    .await?;
                    return Ok(InternalAgentTextResult {
                        invocation_id,
                        internal_run_id,
                        text: output,
                        permission_rule: proposal,
                        input_tokens,
                    });
                }
                Err(error) => {
                    let context_length = error.kind == oven_sdk::ModelErrorKind::ContextLength;
                    only_context_failures &= context_length;
                    if super::model_loop::is_thinking_binding_mismatch(&error) {
                        binding_failure = Some(error.clone());
                    } else {
                        only_binding_failures = false;
                    }
                    last_failure = InternalAgentFailure {
                        code: safe_code("model_failure"),
                        message: safe_error(&error.message),
                        retryable: error.retryable,
                        model_error: Some(model_error_summary(&error)),
                    };
                    previous_backend = Some(backend);
                    if context_length && input.stop_on_context_length {
                        stopped_on_context = true;
                        break;
                    }
                }
            }
        }
        if policy.models.is_empty() {
            self.append_internal_agent_event(
                session,
                parent_run,
                Event::InternalAgentStarted {
                    invocation_id,
                    internal_run_id,
                    kind,
                    backend: InternalAgentBackend::Builtin {
                        name: safe_code("unavailable"),
                        revision: safe_display(UNAVAILABLE_BUILTIN_REVISION),
                    },
                    call,
                },
                execution.actor_direct,
            )
            .await?;
        }
        self.append_internal_agent_event(
            session,
            parent_run,
            Event::internal_agent_finished(
                invocation_id,
                internal_run_id,
                kind,
                cookie_agent_protocol::InternalAgentOutcome::Failed {
                    failure: last_failure,
                },
            ),
            execution.actor_direct,
        )
        .await?;
        if kind == InternalAgentKind::ContextCompaction
            && only_binding_failures
            && let Some(error) = binding_failure
        {
            return Err(error.into());
        }
        if stopped_on_context
            || (kind == InternalAgentKind::ContextCompaction && only_context_failures)
        {
            return Err(ModelError::new(
                oven_sdk::ModelErrorKind::ContextLength,
                "internal agent input exceeds the available model context",
            )
            .into());
        }
        Err(ModelError::invalid_response("internal agent failed safely").into())
    }

    async fn append_internal_agent_event(
        &self,
        session: SessionId,
        run: Option<RunId>,
        event: Event,
        actor_direct: bool,
    ) -> Result<(), EngineError> {
        if actor_direct {
            self.append_direct(
                session,
                run,
                super::event_origin("engine:internal-agent"),
                event,
            )
        } else {
            self.append(
                session,
                run,
                super::event_origin("engine:internal-agent"),
                event,
            )
            .await
        }
    }

    pub(super) fn active_internal_policy(
        &self,
        active: &ActiveRun,
        kind: InternalAgentKind,
    ) -> Result<FrozenInternalAgentPolicy, EngineError> {
        let fallback_index = active.fallback_index.load(Ordering::Acquire) as usize;
        self.internal_agent_policy(
            kind,
            &active.policy,
            active.policy.active_suffix(fallback_index).first(),
        )
    }

    pub(crate) fn freeze_internal_agent_definitions(
        &self,
        owner: &FrozenRunPolicy,
    ) -> Result<Vec<FrozenInternalAgentDefinition>, EngineError> {
        [
            InternalAgentKind::Approval,
            InternalAgentKind::ContextCompaction,
            InternalAgentKind::SessionTitle,
        ]
        .into_iter()
        .map(|kind| {
            let id = internal_agent_id(kind)?;
            // An agent the daemon has no document for, such as the official
            // `approval` before the first refresh, is frozen disabled: its
            // runs end unavailable, which their callers handle, and the run
            // still records one definition per kind.
            match owner.registry.get(&id) {
                Some(resolved) => Self::freeze_internal_agent(kind, id, resolved, owner),
                None => Ok(unavailable_internal_definition(kind, id)),
            }
        })
        .collect()
    }

    fn freeze_internal_agent(
        kind: InternalAgentKind,
        id: AgentId,
        resolved: &crate::runtime_snapshot::ResolvedAgent,
        owner: &FrozenRunPolicy,
    ) -> Result<FrozenInternalAgentDefinition, EngineError> {
        {
            if resolved.document.frontmatter.mode != cookie_agent_config::AgentMode::Internal {
                return Err(EngineError::InvalidRuntimeAgent(id));
            }
            let fallbacks = resolved
                .resolved_fallback
                .iter()
                .filter_map(|fallback| match fallback {
                    crate::runtime_snapshot::ResolvedAgentFallback::ParentModel {
                        variant, ..
                    } => Some(Ok(FrozenInternalAgentFallback::ParentModel {
                        variant: variant.clone(),
                    })),
                    crate::runtime_snapshot::ResolvedAgentFallback::Selection {
                        selection, ..
                    } => owner
                        .runtime
                        .models
                        .model(&selection.model)
                        .is_some_and(|model| {
                            model.model.status
                                == cookie_agent_models::compiler::CompiledModelStatus::Available
                        })
                        .then(|| {
                            crate::model_snapshots::binding_for_selection(
                                &owner.runtime.current_manifest,
                                &owner.runtime.models,
                                selection,
                            )
                            .and_then(|binding| policy::persisted_binding(&binding))
                            .map(|binding| {
                                FrozenInternalAgentFallback::Model {
                                    binding: Box::new(binding),
                                }
                            })
                        }),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let document = &resolved.document;
            let definition = FrozenInternalAgentDefinition {
                kind,
                agent: document.id.clone(),
                description: document.frontmatter.description.clone(),
                document_source: document.source,
                document_fingerprint: Sha256Digest::new(document.document_fingerprint.as_str())
                    .map_err(|_| EngineError::RuntimeCompileFailed)?,
                composed_prompt: document.body.clone(),
                prompt_fingerprint: Sha256Digest::new(document.prompt_fingerprint.as_str())
                    .map_err(|_| EngineError::RuntimeCompileFailed)?,
                enabled: document.frontmatter.enabled,
                max_output_tokens: document.frontmatter.limits.max_output_tokens,
                timeout_ms: document.frontmatter.limits.timeout_ms,
                fallbacks,
            };
            definition
                .validate()
                .map_err(|_| EngineError::RuntimeCompileFailed)?;
            Ok(definition)
        }
    }

    pub(crate) fn internal_agent_policy(
        &self,
        kind: InternalAgentKind,
        owner: &FrozenRunPolicy,
        parent_binding: Option<&cookie_agent_protocol::FrozenModelBinding>,
    ) -> Result<FrozenInternalAgentPolicy, EngineError> {
        // Read at each call, so a configuration apply reaches the next
        // review.
        let approval_ttl = self.inner.config.load().runtime.approval.cache_ttl;
        if let Some(definition) = owner
            .internal_agents
            .iter()
            .find(|definition| definition.kind == kind)
        {
            return frozen_internal_policy_from_definition(
                definition,
                owner,
                parent_binding,
                approval_ttl,
            );
        }
        let id = internal_agent_id(kind)?;
        let Some(resolved) = owner.registry.get(&id) else {
            return unavailable_internal_policy(id, owner);
        };
        if resolved.document.frontmatter.mode != cookie_agent_config::AgentMode::Internal {
            return Err(EngineError::InvalidRuntimeAgent(id));
        }
        let mut models = Vec::new();
        let fallbacks = if resolved.document.frontmatter.enabled {
            resolved.resolved_fallback.as_slice()
        } else {
            &[]
        };
        for fallback in fallbacks {
            match fallback {
                crate::runtime_snapshot::ResolvedAgentFallback::ParentModel { variant, .. } => {
                    if let Some(binding) = parent_binding
                        .and_then(|parent| parent_model(owner, parent, variant.as_ref()))
                    {
                        models.push(binding);
                    }
                }
                crate::runtime_snapshot::ResolvedAgentFallback::Selection { selection, .. } => {
                    if owner
                        .runtime
                        .models
                        .model(&selection.model)
                        .is_some_and(|model| {
                            model.model.status
                                == cookie_agent_models::compiler::CompiledModelStatus::Available
                        })
                    {
                        models.push(crate::model_snapshots::binding_for_selection(
                            &owner.runtime.current_manifest,
                            &owner.runtime.models,
                            selection,
                        )?);
                    }
                }
            }
        }
        let document = &resolved.document;
        let snapshot = cookie_agent_protocol::AgentSnapshot {
            agent: document.id.clone(),
            mode: AgentMode::Internal,
            description: document.frontmatter.description.clone(),
            document_source: document.source,
            document_fingerprint: Sha256Digest::new(document.document_fingerprint.as_str())
                .map_err(|_| EngineError::RuntimeCompileFailed)?,
            composed_prompt: document.body.clone(),
            prompt_fingerprint: Sha256Digest::new(document.prompt_fingerprint.as_str())
                .map_err(|_| EngineError::RuntimeCompileFailed)?,
            max_output_tokens: document.frontmatter.limits.max_output_tokens,
            permissions: Vec::new(),
            delegation: None,
            fallback_chain: models
                .iter()
                .map(policy::persisted_binding)
                .collect::<Result<_, _>>()?,
            selected_suffix_start: 0,
            exposure: Default::default(),
        };
        let limits = &document.frontmatter.limits;
        let inherit_parent_cache = resolved.resolved_fallback.iter().any(|fallback| {
            matches!(
                fallback,
                crate::runtime_snapshot::ResolvedAgentFallback::ParentModel { cache: None, .. }
            )
        });
        let cache_strategies = internal_cache_strategies(
            kind,
            &models,
            Some(resolved),
            owner,
            parent_binding,
            inherit_parent_cache,
            approval_ttl,
        )?;
        Ok(FrozenInternalAgentPolicy {
            agent: snapshot,
            models,
            runtime: Some(Arc::clone(&owner.runtime)),
            limits: InternalAgentLimits {
                max_output_tokens: limits.max_output_tokens,
                inherited_max_output_tokens: owner.agent.max_output_tokens,
                timeout_ms: limits.timeout_ms,
            },
            cache_strategies,
        })
    }
}

/// What an internal agent the daemon has no document for stands in as.
const UNAVAILABLE_DESCRIPTION: &str = "Not available: the daemon has no document for it";
const UNAVAILABLE_PROMPT: &str = "Unavailable.";

/// The frozen definition of internal agent `id` of `kind` when the daemon
/// has no document for it: disabled, so each of its runs ends unavailable.
fn unavailable_internal_definition(
    kind: InternalAgentKind,
    id: AgentId,
) -> FrozenInternalAgentDefinition {
    FrozenInternalAgentDefinition {
        kind,
        agent: id,
        description: UNAVAILABLE_DESCRIPTION.into(),
        document_source: cookie_agent_config::AgentDocumentSource::BuiltIn,
        document_fingerprint: Sha256Digest::of_bytes(b""),
        composed_prompt: UNAVAILABLE_PROMPT.into(),
        prompt_fingerprint: Sha256Digest::of_bytes(UNAVAILABLE_PROMPT.as_bytes()),
        enabled: false,
        max_output_tokens: 0,
        timeout_ms: 0,
        fallbacks: Vec::new(),
    }
}

/// The policy of internal agent `id` when the daemon has no document for
/// it, such as the official `approval` or `title` before the official agents
/// were first fetched: no models, so each of its runs ends unavailable, as
/// a disabled agent's does.
fn unavailable_internal_policy(
    id: AgentId,
    owner: &FrozenRunPolicy,
) -> Result<FrozenInternalAgentPolicy, EngineError> {
    let empty = Sha256Digest::of_bytes(b"");
    Ok(FrozenInternalAgentPolicy {
        agent: cookie_agent_protocol::AgentSnapshot {
            agent: id,
            mode: AgentMode::Internal,
            description: UNAVAILABLE_DESCRIPTION.into(),
            document_source: cookie_agent_config::AgentDocumentSource::BuiltIn,
            document_fingerprint: empty,
            composed_prompt: UNAVAILABLE_PROMPT.into(),
            prompt_fingerprint: Sha256Digest::of_bytes(UNAVAILABLE_PROMPT.as_bytes()),
            max_output_tokens: 0,
            permissions: Vec::new(),
            delegation: None,
            fallback_chain: Vec::new(),
            selected_suffix_start: 0,
            exposure: Default::default(),
        },
        models: Vec::new(),
        runtime: Some(Arc::clone(&owner.runtime)),
        limits: InternalAgentLimits {
            max_output_tokens: 0,
            inherited_max_output_tokens: owner.agent.max_output_tokens,
            timeout_ms: 0,
        },
        cache_strategies: Vec::new(),
    })
}

/// `${parent_model}` for an owner run on `parent`: its binding, or with
/// `variant` set, the binding of the same model in that variant; `None` when
/// that variant is not available.
fn parent_model(
    owner: &FrozenRunPolicy,
    parent: &cookie_agent_protocol::FrozenModelBinding,
    variant: Option<&cookie_agent_identity::ConfiguredVariantRef>,
) -> Option<cookie_agent_protocol::FrozenModelBinding> {
    let Some(variant) = variant else {
        return Some(parent.clone());
    };
    let selection = cookie_agent_protocol::ModelSelection {
        model: parent.selection.model.clone(),
        variant: match variant {
            cookie_agent_identity::ConfiguredVariantRef::Base => None,
            cookie_agent_identity::ConfiguredVariantRef::Named(id) => Some(id.clone()),
        },
    };
    if selection == parent.selection {
        return Some(parent.clone());
    }
    if !crate::runtime_snapshot::selection_available(&owner.runtime.models, &selection) {
        return None;
    }
    crate::model_snapshots::binding_for_selection(
        &owner.runtime.current_manifest,
        &owner.runtime.models,
        &selection,
    )
    .ok()
}

fn internal_agent_id(kind: InternalAgentKind) -> Result<AgentId, EngineError> {
    AgentId::new(match kind {
        InternalAgentKind::Approval => cookie_agent_config::BUILT_IN_APPROVAL_AGENT_ID,
        InternalAgentKind::ContextCompaction => cookie_agent_config::BUILT_IN_COMPACTION_AGENT_ID,
        InternalAgentKind::SessionTitle => cookie_agent_config::BUILT_IN_TITLE_AGENT_ID,
    })
    .map_err(|_| EngineError::RuntimeCompileFailed)
}

fn frozen_internal_policy_from_definition(
    definition: &FrozenInternalAgentDefinition,
    owner: &FrozenRunPolicy,
    parent_binding: Option<&cookie_agent_protocol::FrozenModelBinding>,
    approval_ttl: cookie_agent_config::ApprovalCacheTtl,
) -> Result<FrozenInternalAgentPolicy, EngineError> {
    // A frozen fallback this build cannot read fails the internal agent, as
    // the run's own unreadable binding would fail the run.
    let models = if definition.enabled {
        definition
            .fallbacks
            .iter()
            .filter_map(|fallback| match fallback {
                FrozenInternalAgentFallback::ParentModel { variant } => parent_binding
                    .and_then(|parent| parent_model(owner, parent, variant.as_ref()))
                    .map(Ok),
                FrozenInternalAgentFallback::Model { binding } => {
                    Some(policy::decode_binding(binding))
                }
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let agent = cookie_agent_protocol::AgentSnapshot {
        agent: definition.agent.clone(),
        mode: AgentMode::Internal,
        description: definition.description.clone(),
        document_source: definition.document_source,
        document_fingerprint: definition.document_fingerprint.clone(),
        composed_prompt: definition.composed_prompt.clone(),
        prompt_fingerprint: definition.prompt_fingerprint.clone(),
        max_output_tokens: definition.max_output_tokens,
        permissions: Vec::new(),
        delegation: None,
        fallback_chain: models
            .iter()
            .map(policy::persisted_binding)
            .collect::<Result<_, _>>()?,
        selected_suffix_start: 0,
        exposure: Default::default(),
    };
    let resolved = owner.registry.get(&definition.agent);
    let inherit_parent_cache = resolved.map_or_else(
        || {
            definition
                .fallbacks
                .iter()
                .any(|fallback| matches!(fallback, FrozenInternalAgentFallback::ParentModel { .. }))
        },
        |resolved| {
            resolved.resolved_fallback.iter().any(|fallback| {
                matches!(
                    fallback,
                    crate::runtime_snapshot::ResolvedAgentFallback::ParentModel { cache: None, .. }
                )
            })
        },
    );
    let cache_strategies = internal_cache_strategies(
        definition.kind,
        &models,
        resolved,
        owner,
        parent_binding,
        inherit_parent_cache,
        approval_ttl,
    )?;
    Ok(FrozenInternalAgentPolicy {
        agent,
        models,
        runtime: Some(Arc::clone(&owner.runtime)),
        limits: InternalAgentLimits {
            max_output_tokens: definition.max_output_tokens,
            inherited_max_output_tokens: owner.agent.max_output_tokens,
            timeout_ms: definition.timeout_ms,
        },
        cache_strategies,
    })
}

fn internal_cache_strategies(
    kind: InternalAgentKind,
    models: &[cookie_agent_protocol::FrozenModelBinding],
    resolved: Option<&crate::runtime_snapshot::ResolvedAgent>,
    owner: &FrozenRunPolicy,
    parent_binding: Option<&cookie_agent_protocol::FrozenModelBinding>,
    inherit_parent_cache: bool,
    approval_ttl: cookie_agent_config::ApprovalCacheTtl,
) -> Result<Vec<Option<cookie_agent_models::adapters::CacheStrategyConfig>>, EngineError> {
    models
        .iter()
        .map(|binding| {
            let mut strategy = if inherit_parent_cache && parent_binding == Some(binding) {
                owner.raw_cache_strategy(binding)
            } else {
                policy::resolve_cache_strategy(
                    resolved,
                    binding,
                    &owner.runtime,
                    owner.cache_layer,
                )?
            };
            match kind {
                // The reviewer's conversation grows by one turn per review,
                // so a rolling marker lets the next review read it back
                // (approval reviewer spec section 5).
                InternalAgentKind::Approval => {
                    strategy = policy::reviewer_cache_strategy(strategy, binding, approval_ttl).0;
                }
                InternalAgentKind::SessionTitle => {
                    if let Some(cookie_agent_models::adapters::CacheStrategyConfig::Anthropic(
                        strategy,
                    )) = &mut strategy
                    {
                        strategy.rolling = None;
                    }
                }
                InternalAgentKind::ContextCompaction => {}
            }
            Ok(strategy)
        })
        .collect()
}

/// The wait before retrying `error` on the same model after `retries`
/// retries, or `None` when it falls back instead: the error is not a
/// transient one, `[model_retry]`'s budget for its class is spent, or the
/// wait would not end before the model's deadline, `remaining` from now. A
/// negative budget is therefore bounded by the deadline too.
fn internal_retry_delay(
    error: &ModelError,
    retries: u32,
    remaining: std::time::Duration,
    retry: &cookie_agent_config::ModelRetryConfig,
    jitter_basis: u64,
) -> Option<std::time::Duration> {
    let budget = if super::model_loop::is_overload_retry(error) {
        retry.overload_retries
    } else if crate::model_policy::classify(error) == crate::model_policy::ErrorPolicy::RetryEntry {
        retry.standard_retries
    } else {
        return None;
    };
    if !super::model_loop::retry_budget_allows(budget, retries) {
        return None;
    }
    let delay = super::model_loop::model_retry_delay(
        retries,
        error.diagnostics.retry_after,
        jitter_basis,
        std::time::Duration::from_millis(retry.backoff_ceiling_ms),
    );
    (delay < remaining).then_some(delay)
}

pub(super) fn internal_timeout_ms(configured: u64) -> u64 {
    if configured == 0 {
        DEFAULT_INTERNAL_TIMEOUT_MS
    } else {
        configured
    }
}

fn internal_timeout_message(timeout_ms: u64) -> String {
    format!(
        "internal agent client-side timeout after {}s",
        timeout_ms.div_ceil(1000)
    )
}

/// The effective per-binding output cap for an internal agent request.
///
/// Internal agents run on `${parent_model}` by default, so they inherit the
/// owner run's output cap the same way they inherit its model: when the
/// internal agent's own document cap is `0` (the default for authored and
/// built-in internal agents alike), the owner run's document cap applies
/// instead. The result is `min(model output limit, first nonzero of [internal
/// document cap, inherited owner cap])`; when both caps are zero the model's
/// request default applies (see `policy::effective_max_output_tokens`).
///
/// An explicit nonzero internal document cap therefore still wins over
/// inheritance, subject to the model minimum. That is also what keeps replay
/// faithful: sessions frozen under the older defaults carry a nonzero
/// `FrozenInternalAgentDefinition::max_output_tokens` (2,048 / 4,096 / 128),
/// and the min rule honours that frozen value instead of inheriting.
pub(super) fn internal_agent_output_limit(
    binding: &cookie_agent_protocol::FrozenModelBinding,
    policy: &FrozenInternalAgentPolicy,
) -> Option<u64> {
    let document = if policy.limits.max_output_tokens == 0 {
        policy.limits.inherited_max_output_tokens
    } else {
        policy.limits.max_output_tokens
    };
    crate::policy::effective_max_output_tokens(binding, document)
}

fn internal_model_request(
    mut history: Vec<oven_sdk::HistoryTurn>,
    tools: Vec<ToolDefinition>,
    max_output_tokens: Option<u64>,
) -> ModelRequest {
    project_internal_history(&mut history);
    let mut request = ModelRequest::new(history).with_tools(tools);
    request.inference.max_output_tokens = max_output_tokens;
    request
}

fn project_internal_history(history: &mut [oven_sdk::HistoryTurn]) {
    for turn in history {
        match turn {
            oven_sdk::HistoryTurn::System(_) => {}
            oven_sdk::HistoryTurn::User(message) => {
                for part in &mut message.content {
                    if let oven_sdk::InputPart::File(file) = part {
                        *part = oven_sdk::InputPart::Text(oven_sdk::TextPart::new(
                            attachment_placeholder(&file.media_type),
                        ));
                    }
                }
            }
            oven_sdk::HistoryTurn::Assistant(turn) => {
                for part in &mut turn.message.content {
                    match part {
                        oven_sdk::AssistantPart::File(file) => {
                            *part = oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new(
                                attachment_placeholder(&file.media_type),
                            ));
                        }
                        oven_sdk::AssistantPart::ToolResult(result) => {
                            project_tool_content(&mut result.content);
                        }
                        _ => {}
                    }
                }
            }
            oven_sdk::HistoryTurn::Tool(message) => {
                for result in &mut message.results {
                    project_tool_content(&mut result.content);
                }
            }
        }
    }
}

fn project_tool_content(content: &mut oven_sdk::ToolContent) {
    let oven_sdk::ToolContent::Mixed(values) = content else {
        return;
    };
    for value in values {
        if let oven_sdk::ContentValue::File(file) = value {
            *value = oven_sdk::ContentValue::Text(attachment_placeholder(&file.media_type));
        }
    }
}

fn attachment_placeholder(media_type: &str) -> String {
    // Lenticular brackets keep the marker distinct from plausible authored prose, so the
    // summarizer never mistakes real text for an elision notice.
    format!("\u{27e6}elided media attachment: {media_type}\u{27e7}")
}

/// Why a strict internal agent's answer cannot be used, as a failure code and
/// message, or `None` when its text can be. Only the text parts are ever used,
/// so provider payloads that follow it (continuation markers, citations,
/// files, reasoning, any adapter's extensions) are ignored. A tool call is
/// not: the model wanted to keep working, so its text is a preamble rather
/// than the answer, and compaction would replace the history with it.
fn rejected_internal_output(
    parts: &[oven_sdk::AssistantPart],
    reject_non_text: bool,
) -> Option<(&'static str, &'static str)> {
    if !reject_non_text {
        return None;
    }
    if parts.iter().any(|part| {
        matches!(
            part,
            oven_sdk::AssistantPart::ToolCall(_) | oven_sdk::AssistantPart::ToolApproval(_)
        )
    }) {
        return Some((
            "invalid_non_text_output",
            "internal agent returned a tool call instead of an answer",
        ));
    }
    let has_text = parts.iter().any(
        |part| matches!(part, oven_sdk::AssistantPart::Text(text) if !text.text.trim().is_empty()),
    );
    (!has_text).then_some(("empty_output", "internal agent returned no text"))
}

/// Expands an internal agent's frozen document body, substituting
/// `default_prompt` for `{{default_prompt}}`.
pub(super) fn expand_internal_prompt(
    policy: &FrozenInternalAgentPolicy,
    default_prompt: &str,
) -> String {
    cookie_agent_config::render_internal_prompt(
        &policy.agent.composed_prompt,
        cookie_agent_config::InternalPromptValues {
            default_prompt,
            focus: None,
        },
    )
}

/// A stateless internal request: one system turn, then one user turn.
pub(super) fn internal_text_history(
    system_prompt: String,
    input: String,
) -> Vec<oven_sdk::HistoryTurn> {
    vec![
        oven_sdk::HistoryTurn::system(oven_sdk::SystemMessage::new(vec![
            oven_sdk::SystemPart::Text(oven_sdk::TextPart::new(system_prompt)),
        ])),
        oven_sdk::HistoryTurn::user(oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(
            oven_sdk::TextPart::new(input),
        )])),
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        internal_model_request, internal_retry_delay, internal_timeout_message,
        internal_timeout_ms, rejected_internal_output,
    };
    use cookie_agent_config::ModelRetryConfig;
    use oven_sdk::{
        ContentValue, FilePart, FileSource, HistoryTurn, InputPart, ToolContent, ToolMessage,
        ToolResultPart, UserMessage,
    };
    use oven_sdk::{ModelError, ModelErrorKind};
    use std::time::Duration;

    #[test]
    fn internal_model_requests_are_structurally_toolless() {
        let request = internal_model_request(Vec::new(), Vec::new(), Some(128));
        assert!(request.tools.is_empty());
        assert_eq!(request.inference.max_output_tokens, Some(128));
    }

    fn retry_config(standard: i64, overload: i64) -> ModelRetryConfig {
        ModelRetryConfig {
            standard_retries: standard,
            overload_retries: overload,
            backoff_ceiling_ms: 60_000,
        }
    }

    #[test]
    fn transient_internal_failures_retry_within_their_class_budget() {
        let roomy = Duration::from_secs(60);
        let transport = ModelError::transport("connection reset");
        let config = retry_config(2, 4);
        assert!(internal_retry_delay(&transport, 0, roomy, &config, 0).is_some());
        assert!(internal_retry_delay(&transport, 1, roomy, &config, 0).is_some());
        assert!(internal_retry_delay(&transport, 2, roomy, &config, 0).is_none());
        // Overload and retryable 503s spend the overload budget instead.
        let overloaded = ModelError::provider("unavailable")
            .with_retryable(true)
            .with_http_status(503);
        assert!(internal_retry_delay(&overloaded, 3, roomy, &config, 0).is_some());
        assert!(internal_retry_delay(&overloaded, 4, roomy, &config, 0).is_none());
        // A zero budget disables retries for that class.
        assert!(internal_retry_delay(&transport, 0, roomy, &retry_config(0, 4), 0).is_none());
    }

    #[test]
    fn permanent_internal_failures_fall_back_without_retrying() {
        let roomy = Duration::from_secs(60);
        let config = retry_config(3, 5);
        for error in [
            ModelError::new(ModelErrorKind::InvalidRequest, "bad request").with_http_status(400),
            ModelError::new(ModelErrorKind::Auth, "unauthorized").with_http_status(401),
            ModelError::new(ModelErrorKind::ContextLength, "too long"),
            ModelError::new(ModelErrorKind::ReasoningPrefixMismatch, "stale reasoning"),
        ] {
            assert!(
                internal_retry_delay(&error, 0, roomy, &config, 0).is_none(),
                "{error:?}"
            );
        }
    }

    #[test]
    fn internal_retries_never_wait_past_the_model_deadline() {
        let transport = ModelError::transport("connection reset");
        let config = retry_config(3, 5);
        // The first wait is 750 ms to 1250 ms.
        assert!(
            internal_retry_delay(&transport, 0, Duration::from_millis(1_300), &config, 0).is_some()
        );
        assert!(
            internal_retry_delay(&transport, 0, Duration::from_millis(700), &config, 0).is_none()
        );
        // A Retry-After longer than what is left falls back at once.
        let limited = ModelError::rate_limited("slow down")
            .with_http_status(429)
            .with_retry_after(Duration::from_secs(90));
        assert!(internal_retry_delay(&limited, 0, Duration::from_secs(60), &config, 0).is_none());
        assert_eq!(
            internal_retry_delay(&limited, 0, Duration::from_secs(120), &config, 0),
            Some(Duration::from_secs(90))
        );
        // An unlimited budget is still bounded by the deadline: late waits
        // reach the 60 s ceiling (45 s at the lowest jitter).
        let unlimited = retry_config(-1, -1);
        assert!(
            internal_retry_delay(&transport, 1_000, Duration::from_secs(30), &unlimited, 0)
                .is_none()
        );
        assert!(
            internal_retry_delay(&transport, 0, Duration::from_secs(60), &unlimited, 0).is_some()
        );
    }

    #[test]
    fn configured_internal_timeout_is_honored_exactly() {
        assert_eq!(internal_timeout_ms(180_000), 180_000);
    }

    #[test]
    fn zero_internal_timeout_uses_default() {
        assert_eq!(internal_timeout_ms(0), 30_000);
    }

    #[test]
    fn internal_timeout_error_includes_duration() {
        assert_eq!(
            internal_timeout_message(180_000),
            "internal agent client-side timeout after 180s"
        );
    }

    #[test]
    fn compaction_rejects_tool_calls_instead_of_executing_them() {
        let parts = vec![oven_sdk::AssistantPart::ToolCall(
            oven_sdk::ToolCallPart::new("call", "read", serde_json::json!({"path":"x"})),
        )];
        assert_eq!(
            rejected_internal_output(&parts, true).map(|(code, _)| code),
            Some("invalid_non_text_output")
        );
        assert_eq!(rejected_internal_output(&parts, false), None);
    }

    #[test]
    fn approval_rejects_json_plus_tool_call_hybrids() {
        let parts = vec![
            oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new(r#"{"decision":"allow"}"#)),
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call",
                "read",
                serde_json::json!({"path":"secret"}),
            )),
        ];
        assert!(rejected_internal_output(&parts, true).is_some());
    }

    #[test]
    fn text_is_used_whatever_provider_payload_accompanies_it() {
        // ChatGPT's Responses adapter (`oven.openai-compatible.responses.chatgpt`)
        // follows a summary with a message continuation marker; any adapter's
        // extensions, reasoning, and files are payload the text is used without.
        let mut marker = oven_sdk::CustomPart::new(
            "openai.responses.message_continuation",
            serde_json::json!({"item_sha256":"0123456789abcdef".repeat(4)}),
        );
        marker.metadata = Some(std::collections::BTreeMap::from([(
            "phase".into(),
            serde_json::json!("final_answer"),
        )]));
        let payload = vec![
            oven_sdk::AssistantPart::Reasoning(oven_sdk::ReasoningPart::new("weighing risk")),
            oven_sdk::AssistantPart::Custom(marker),
            oven_sdk::AssistantPart::Custom(oven_sdk::CustomPart::new(
                "azure.openai.responses.reasoning_continuation",
                serde_json::json!({"item_id":"r","encrypted_sha256":"x"}),
            )),
            oven_sdk::AssistantPart::Custom(oven_sdk::CustomPart::new(
                "unknown.custom",
                serde_json::Value::Null,
            )),
            oven_sdk::AssistantPart::File(FilePart::image(
                "image/png",
                FileSource::Bytes(bytes::Bytes::from_static(b"image")),
            )),
        ];
        let mut parts = vec![oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new(
            "## Objective",
        ))];
        parts.extend(payload.clone());
        assert_eq!(rejected_internal_output(&parts, true), None);

        // Payload without text is no answer.
        assert_eq!(
            rejected_internal_output(&payload, true).map(|(code, _)| code),
            Some("empty_output")
        );
        let blank = vec![oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new(
            " \n",
        ))];
        assert!(rejected_internal_output(&blank, true).is_some());
        // Titles keep their non-strict text extraction.
        assert_eq!(rejected_internal_output(&payload, false), None);
    }

    #[test]
    fn internal_request_wire_history_replaces_all_files_with_placeholders() {
        let file = || {
            FilePart::image(
                "image/png",
                FileSource::Bytes(bytes::Bytes::from_static(b"raw-media-bytes")),
            )
        };
        let history = vec![
            HistoryTurn::user(UserMessage::new(vec![InputPart::File(file())])),
            HistoryTurn::tool(ToolMessage::new(vec![ToolResultPart::new(
                "call",
                ToolContent::Mixed(vec![ContentValue::File(file())]),
            )])),
        ];

        let request = internal_model_request(history, Vec::new(), None);
        let wire = serde_json::to_value(request).expect("serialize internal request");
        assert_eq!(
            wire["history"][0]["value"]["content"][0],
            serde_json::json!({
                "type": "text",
                "value": {
                    "text": "\u{27e6}elided media attachment: image/png\u{27e7}",
                    "metadata": null
                }
            })
        );
        assert_eq!(
            wire["history"][1]["value"]["results"][0]["content"]["value"][0],
            serde_json::json!({
                "type": "text",
                "value": "\u{27e6}elided media attachment: image/png\u{27e7}"
            })
        );
        assert!(!wire.to_string().contains("raw-media-bytes"));
    }

    #[test]
    fn an_internal_agent_without_a_document_is_frozen_disabled_and_valid() {
        for kind in [
            cookie_agent_protocol::InternalAgentKind::Approval,
            cookie_agent_protocol::InternalAgentKind::SessionTitle,
        ] {
            let definition = super::unavailable_internal_definition(
                kind,
                cookie_agent_protocol::AgentId::new("approval").expect("agent ID"),
            );
            assert!(!definition.enabled);
            assert!(definition.fallbacks.is_empty());
            // A run's `run_started` carries it, so it must validate.
            assert_eq!(definition.validate(), Ok(()));
        }
    }
}
