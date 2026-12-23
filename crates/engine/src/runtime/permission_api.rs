//! Session permissions as clients reach them: previews of a new session's
//! effective permissions, and reading and changing a live session's
//! overlay. The rules themselves are `cookie_agent_engine_permissions`.

use std::collections::HashSet;

use cookie_agent_protocol::*;

use super::{Engine, EngineError};
use crate::permissions::*;

impl Engine {
    /// The agent whose rules govern `session`
    /// (`docs/site/specs/session-setup.md` section 8): its live run's, else
    /// the session's agent with the rules and tool exposure the registry
    /// gives it now. An agent that is gone gives no agent rules.
    pub(crate) fn governing_agent(
        &self,
        session: &crate::session::SessionProjection,
    ) -> Result<std::sync::Arc<AgentSnapshot>, EngineError> {
        if let Some((_, run, _)) = session.log.last_run_started()
            && let Some(policy) = self.active_run_policy(run)
        {
            return Ok(std::sync::Arc::new(policy.agent.clone()));
        }
        let selection = session
            .log
            .state()
            .model()
            .selection
            .clone()
            .unwrap_or_else(|| session.meta.creation_selection.clone());
        let runtime = self.current_runtime();
        let agents = runtime
            .agents_for_preset(selection.preset.as_deref())
            .or_else(|_| runtime.agents_for_preset(None));
        let delegated = matches!(session.meta.origin, SessionOrigin::Delegated { .. });
        let memory = self.memory_variables(session.meta.session_id);
        let mut agent = match governing_agent(session) {
            Some(stored) => (*stored).clone(),
            // A log of history format 9 froze no agent: the base is the
            // session's agent as the registry resolves it now, or, for one
            // that is gone, the default agent's snapshot under the gone
            // agent's name, whose rules are then dropped (section 7).
            None => {
                let agents = agents
                    .as_deref()
                    .map_err(|_| EngineError::NoRunnableModel)?;
                let resolved = agents
                    .get(&selection.agent)
                    .or_else(|| crate::policy::default_root_agent(agents))
                    .ok_or(EngineError::NoRunnableModel)?;
                crate::policy::agent_snapshot(
                    resolved,
                    agents,
                    Vec::new(),
                    Some(
                        session
                            .delegation_ceiling()
                            .unwrap_or(self.inner.config.load().runtime.delegation.max_depth),
                    ),
                    delegated,
                    &memory,
                )?
            }
        };
        agent.agent = selection.agent;
        Ok(std::sync::Arc::new(with_current_rules(
            agent,
            agents.as_deref().ok(),
            delegated,
            &memory,
        )))
    }

    /// The memory rule variables of a session created with the default
    /// attachments: their machines, and no project.
    fn new_session_memory_variables(&self) -> MemoryVariables {
        let mut machines = Vec::<String>::new();
        for attachment in self.default_attachments() {
            if let Some(machine) = self.runtime_machine(attachment.runtime_id.as_str())
                && !machines.iter().any(|known| known == machine.as_str())
            {
                machines.push(machine.as_str().to_owned());
            }
        }
        MemoryVariables {
            machines,
            project: None,
        }
    }

    /// The effective permissions a session created with `selection` and the
    /// overlay `rules` would have, computed exactly as for a live session.
    pub async fn preview_session_permissions(
        &self,
        selection: &RunSelection,
        rules: Vec<PermissionRule>,
    ) -> Result<Vec<EffectivePermissionAction>, EngineError> {
        check_rule_selectors(&rules).map_err(EngineError::Permission)?;
        let overlay = SessionPermissionOverlay {
            rules,
            ..SessionPermissionOverlay::empty()
        };
        overlay
            .validate()
            .map_err(|error| EngineError::Permission(error.to_string()))?;
        self.reconcile_provider_store_off_worker().await?;
        let (_, policy) = self.freeze_selection_policy(selection)?;
        // As its runs will: with the memory rules of the machines it attaches.
        let agent = with_current_rules(
            policy.agent.clone(),
            Some(&policy.registry),
            false,
            &self.new_session_memory_variables(),
        );
        Ok(effective_permission_view(&agent, false, &overlay, &[]))
    }

    pub fn get_session_permissions(
        &self,
        session_id: SessionId,
    ) -> Result<SessionPermissionGetResult, EngineError> {
        let session = self.inner.store.get(session_id)?;
        let policy = self.governing_agent(&session)?;
        let declared = self.declared_permission_actions(session_id)?;
        let delegated = matches!(session.meta.origin, SessionOrigin::Delegated { .. });
        Ok(SessionPermissionGetResult {
            permissions: effective_permission_view(
                &policy,
                delegated,
                &session.permission_overlay,
                &declared,
            ),
            current_mode: Some(self.permission_mode(session_id)),
            suggestions: session.permission_overlay.suggestions.clone(),
        })
    }

    /// The actions the tools of every source of `session` are checked under,
    /// visible or not, in source order.
    fn declared_permission_actions(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<PermissionAction>, EngineError> {
        let context = cookie_agent_runtime_api::SessionToolContext::new(session_id);
        let mut actions = Vec::new();
        for source in self.session_tool_sources(session_id)? {
            for tool in source
                .provider
                .tools_for_session(&context)
                .map_err(|error| EngineError::ToolFailed(error.to_string()))?
            {
                if let Some(Ok(action)) = tool
                    .permission_name
                    .as_deref()
                    .map(PermissionPipeline::action_for_permission_name)
                    && !actions.contains(&action)
                {
                    actions.push(action);
                }
            }
        }
        Ok(actions)
    }

    /// Sets the overlay rule for `action` (qualified by `runtime` when given)
    /// on `resource`. A change that makes the rule stricter for any runtime
    /// the session uses invalidates that action's tree grants there.
    pub async fn set_session_permission(
        &self,
        session_id: SessionId,
        action: &PermissionAction,
        runtime: Option<RuntimeId>,
        resource: WildcardPattern,
        effect: PermissionEffect,
    ) -> Result<SessionPermissionMutationResult, EngineError> {
        let key = PermissionRuleKey {
            action: action.clone(),
            runtime,
            resource,
        };
        check_rule_key(&key).map_err(EngineError::Permission)?;
        self.edit_session_permission(session_id, key, Some(effect))
            .await
    }

    /// Removes the owner or reviewer overlay rule with this exact key.
    pub async fn clear_session_permission(
        &self,
        session_id: SessionId,
        action: &PermissionAction,
        runtime: Option<RuntimeId>,
        resource: &WildcardPattern,
    ) -> Result<SessionPermissionMutationResult, EngineError> {
        let key = PermissionRuleKey {
            action: action.clone(),
            runtime,
            resource: resource.clone(),
        };
        self.edit_session_permission(session_id, key, None).await
    }

    async fn edit_session_permission(
        &self,
        session_id: SessionId,
        key: PermissionRuleKey,
        effect: Option<PermissionEffect>,
    ) -> Result<SessionPermissionMutationResult, EngineError> {
        let _mutation = self
            .inner
            .approvals
            .permission_overlay_mutation
            .lock()
            .await;
        self.on_actor_unreconciled(session_id, move |engine| {
            let session = engine.inner.store.get(session_id)?;
            let mut overlay = session.permission_overlay.clone();
            replace_owner_rule(&mut overlay, &key, effect);
            if effect.is_none() && overlay == session.permission_overlay {
                return Ok(());
            }
            validate_overlay(&overlay)?;
            let policy = engine.governing_agent(&session)?;
            let scopes = engine.overlay_effect_scopes(&session, key.runtime.as_ref());
            let effects = |overlay| {
                rule_effects(
                    &policy,
                    overlay,
                    &key.action,
                    key.resource.as_str(),
                    &scopes,
                )
            };
            // A representative pattern probe can miss parts of a reviewer
            // grant (e.g. a workspace variable or a narrower grant inside a
            // new owner Ask). Be conservative when revoking or potentially
            // shadowing such a grant with a stricter owner rule.
            let removed_grant = effect != Some(PermissionEffect::Allow)
                && overlay.reviewer_rules.len() != session.permission_overlay.reviewer_rules.len();
            let shadowed_grant =
                matches!(effect, Some(PermissionEffect::Ask | PermissionEffect::Deny))
                    && overlay.reviewer_rules.iter().any(|rule| {
                        rule.key.action == key.action
                            && key
                                .runtime
                                .as_ref()
                                .is_none_or(|runtime| rule.key.runtime.as_ref() == Some(runtime))
                    });
            if removed_grant
                || shadowed_grant
                || stricter(&effects(&session.permission_overlay), &effects(&overlay))
            {
                engine.invalidate_action_grants(
                    session_id,
                    &session.meta.origin,
                    &key.action,
                    key.runtime,
                )?;
            }
            engine
                .inner
                .store
                .update_settings(session_id, |settings| settings.permission_overlay = overlay)?;
            Ok(())
        })
        .await?;
        let result = self.get_session_permissions(session_id)?;
        Ok(SessionPermissionMutationResult {
            permissions: result.permissions,
        })
    }

    /// Builds an allow-overlay for the approval flow to commit atomically
    /// with its verdict. The caller holds the session actor and the
    /// permission-overlay mutation lock through preparation and commit.
    pub(in crate::runtime) fn prepare_session_allow_rule(
        &self,
        session_id: SessionId,
        key: &PermissionRuleKey,
        reviewer: Option<ReviewerPermissionAttribution>,
    ) -> Result<SessionPermissionOverlay, EngineError> {
        let session = self.inner.store.get(session_id)?;
        let mut overlay = session.permission_overlay.clone();
        if let Some(attribution) = reviewer {
            check_reviewer_rule_key(key).map_err(EngineError::Permission)?;
            if overlay.rules.iter().any(|rule| key.identifies(rule)) {
                return Err(EngineError::Permission(
                    "the approval agent cannot replace an owner rule".into(),
                ));
            }
            overlay.reviewer_rules.retain(|rule| rule.key != *key);
            overlay.reviewer_rules.push(ReviewerPermissionRule {
                key: key.clone(),
                attribution,
            });
        } else {
            check_rule_key(key).map_err(EngineError::Permission)?;
            if key.runtime.is_none() && key.action.takes_runtime_selector() {
                return Err(EngineError::Permission(format!(
                    "an approval-saved rule for `{}` must name a runtime",
                    key.action
                )));
            }
            let policy = self.governing_agent(&session)?;
            let scopes = self.overlay_effect_scopes(&session, key.runtime.as_ref());
            if scopes
                .iter()
                .any(|scope| conflicts_with_normal_rule(&policy, &overlay, key, scope))
            {
                return Err(EngineError::Permission(
                    "this approval rule would replace an existing ask or deny; edit it in Permissions instead".into(),
                ));
            }
            replace_owner_rule(&mut overlay, key, Some(PermissionEffect::Allow));
        }
        validate_overlay(&overlay)?;
        Ok(overlay)
    }

    /// Replaces only the approval suggestions; the active policy is unchanged.
    pub async fn set_session_permission_suggestions(
        &self,
        session_id: SessionId,
        suggestions: Vec<PermissionRuleSuggestion>,
    ) -> Result<SessionPermissionGetResult, EngineError> {
        for suggestion in &suggestions {
            check_rule_key(&suggestion.key).map_err(EngineError::Permission)?;
        }
        let _mutation = self
            .inner
            .approvals
            .permission_overlay_mutation
            .lock()
            .await;
        self.on_actor_unreconciled(session_id, move |engine| {
            let session = engine.inner.store.get(session_id)?;
            if session.permission_overlay.suggestions == suggestions {
                return Ok(());
            }
            let overlay = SessionPermissionOverlay {
                suggestions,
                ..session.permission_overlay.clone()
            };
            validate_overlay(&overlay)?;
            engine.inner.store.update_settings(session_id, |settings| {
                settings.permission_overlay.suggestions = overlay.suggestions;
            })?;
            Ok(())
        })
        .await?;
        self.get_session_permissions(session_id)
    }

    /// The scopes an overlay rule can affect in `session`: for a rule
    /// qualified by `runtime`, each attachment of that runtime ID (or the
    /// runtime without a workspace when none is attached); for an
    /// unqualified rule, the base layer and every attachment.
    fn overlay_effect_scopes(
        &self,
        session: &cookie_agent_engine_store::session::SessionProjection,
        runtime: Option<&RuntimeId>,
    ) -> Vec<OwnedScope> {
        let attachments = self.attachments_of(session);
        let root = self.root_session_of(session.meta.session_id);
        let mut scopes = attachments
            .iter()
            .filter(|attachment| runtime.is_none_or(|runtime| &attachment.runtime_id == runtime))
            .map(|attachment| OwnedScope {
                runtime: Some(attachment.runtime_id.as_str().to_owned()),
                workspace: attachment
                    .workspace
                    .as_deref()
                    .map(std::path::PathBuf::from),
                home: self.attachment_home(root, attachment),
                platform: self.attachment_platform(root, attachment),
            })
            .collect::<Vec<_>>();
        match runtime {
            None => scopes.push(OwnedScope::default()),
            Some(runtime) if scopes.is_empty() => {
                scopes.push(OwnedScope {
                    runtime: Some(runtime.as_str().to_owned()),
                    workspace: None,
                    home: self.runtime_home(runtime.as_str()),
                    platform: self.runtime_platform(runtime.as_str()),
                });
            }
            Some(_) => {}
        }
        scopes
    }

    /// The home directory the runtime of `attachment` reported: its running
    /// instance's, else the one its runtime last reported.
    fn attachment_home(
        &self,
        root: SessionId,
        attachment: &cookie_agent_protocol::RuntimeAttachment,
    ) -> Option<String> {
        self.inner
            .runtimes
            .instance(root, attachment)
            .and_then(|instance| instance.info().home().map(str::to_owned))
            .or_else(|| self.runtime_home(attachment.runtime_id.as_str()))
    }

    /// The platform the runtime of `attachment` reported: its running
    /// instance's workspace's, else the one its runtime last reported.
    fn attachment_platform(
        &self,
        root: SessionId,
        attachment: &cookie_agent_protocol::RuntimeAttachment,
    ) -> Option<String> {
        self.inner
            .runtimes
            .instance(root, attachment)
            .and_then(|instance| {
                instance
                    .info()
                    .workspace()
                    .and_then(|workspace| workspace.platform().map(str::to_owned))
            })
            .or_else(|| self.runtime_platform(attachment.runtime_id.as_str()))
    }

    /// The platform the runtime with ID `runtime_id` last reported, whose
    /// paths its permission resources are.
    pub fn runtime_platform(&self, runtime_id: &str) -> Option<String> {
        self.inner
            .runtimes
            .templates()
            .into_iter()
            .find(|template| template.runtime_id == runtime_id)
            .and_then(|template| template.listing.platform)
    }

    /// The home directory the runtime with ID `runtime_id` last reported.
    pub fn runtime_home(&self, runtime_id: &str) -> Option<String> {
        self.inner
            .runtimes
            .templates()
            .into_iter()
            .find(|template| template.runtime_id == runtime_id)
            .and_then(|template| template.listing.home)
    }

    fn invalidate_action_grants(
        &self,
        session_id: SessionId,
        origin: &SessionOrigin,
        action: &PermissionAction,
        runtime: Option<RuntimeId>,
    ) -> Result<(), EngineError> {
        let root = match origin {
            SessionOrigin::Root => session_id,
            SessionOrigin::Delegated {
                root_session_id, ..
            } => *root_session_id,
        };
        let grants = self
            .inner
            .approvals
            .store
            .for_root(root)
            .into_iter()
            .filter(|grant| {
                runtime
                    .as_ref()
                    .is_none_or(|runtime| grant.runtime_id.as_ref() == Some(runtime))
                    && grant
                        .resources
                        .iter()
                        .any(|resource| resource.capability == *action)
            })
            .collect::<Vec<_>>();
        let ids = grants
            .iter()
            .map(|grant| grant.grant_id)
            .collect::<HashSet<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        let digests = grants
            .iter()
            .flat_map(|grant| grant.resources.iter())
            .filter(|resource| resource.capability == *action)
            .map(|resource| resource.binding_digest.digest().clone())
            .collect();
        self.inner.grant_journals.for_root(root)?.invalidate(
            root,
            ids.iter().copied().collect(),
            digests,
        )?;
        self.inner.approvals.store.invalidate_grants(&ids);
        Ok(())
    }
}

/// Saving from an approval is not a confirmed replacement of the policy.
/// Refuse an existing non-allow with this pattern, including an unqualified
/// rule that would lose to a newly scoped one. The panel can still edit it.
fn conflicts_with_normal_rule(
    policy: &AgentSnapshot,
    overlay: &SessionPermissionOverlay,
    key: &PermissionRuleKey,
    scope: &OwnedScope,
) -> bool {
    let home = scope.home.as_deref();
    let resource = expand_home_pattern(key.resource.as_str(), home);
    MergedRules::of(policy, Some(overlay), home)
        .rules()
        .iter()
        .map(|merged| merged.rule)
        .filter(|rule| {
            rule.action == key.action
                && rule.applies_to(scope.runtime.as_deref())
                && expand_home_pattern(rule.resource.as_str(), home) == resource
        })
        .max_by_key(|rule| rule.runtime.is_some())
        .is_some_and(|rule| rule.effect != PermissionEffect::Allow)
}

fn replace_owner_rule(
    overlay: &mut SessionPermissionOverlay,
    key: &PermissionRuleKey,
    effect: Option<PermissionEffect>,
) {
    overlay.rules.retain(|rule| !key.identifies(rule));
    overlay.reviewer_rules.retain(|rule| rule.key != *key);
    if let Some(effect) = effect {
        overlay.rules.push(key.with_effect(effect));
    }
}

fn validate_overlay(overlay: &SessionPermissionOverlay) -> Result<(), EngineError> {
    overlay
        .validate()
        .map_err(|error| EngineError::Permission(error.to_string()))
}

/// `agent` with the rules and tool exposure its document in `agents` gives
/// it now, its memory rules expanded for `memory`; no agent rules when it is
/// gone or of a mode it cannot run in.
fn with_current_rules(
    mut agent: AgentSnapshot,
    agents: Option<&crate::runtime_snapshot::AgentRegistry>,
    delegated: bool,
    memory: &MemoryVariables,
) -> AgentSnapshot {
    let current = agents
        .and_then(|agents| agents.get(&agent.agent))
        .filter(|resolved| {
            let mode = resolved.document.frontmatter.mode;
            resolved.document.frontmatter.enabled
                && mode != cookie_agent_config::AgentMode::Internal
                && (delegated || mode != cookie_agent_config::AgentMode::Subagent)
        });
    match current {
        Some(resolved) => {
            agent.permissions = agent_permission_rules(&resolved.document, delegated, memory);
            agent.exposure = resolved.document.frontmatter.exposure.clone();
        }
        None => agent.permissions.clear(),
    }
    agent
}
