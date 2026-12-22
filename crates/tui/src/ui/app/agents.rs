//! Agent, model, and variant drafts plus permission-mode state.

use super::*;

use cookie_agent_client_state::model_draft::DRAFT_PUBLISH_DELAY;

/// How the TUI names the choice of no preset: the shared agents only.
pub(super) const DEFAULT_PRESET: &str = "default";

impl App {
    /// Root-selectable agents: exactly the descriptors with
    /// `runnable_as_root = true`.
    pub(in crate::ui) fn selectable_agents(&self) -> Vec<&AgentDescriptor> {
        let preset = self
            .draft
            .as_ref()
            .and_then(|draft| draft.preset.as_deref())
            .or_else(|| {
                self.selected_session_meta()
                    .and_then(|session| session.creation_selection.preset.as_deref())
            });
        self.root_agents_for_preset(preset)
    }

    /// The agent picker's rows: the root-runnable agents, then the root
    /// agents that cannot run now, shown dimmed with why and not pickable.
    /// Whether `/new` can skip the agent picker: one agent can start the
    /// session, or the daemon's default agent is among those that can.
    pub(super) fn new_session_agent_is_settled(&self) -> bool {
        let candidates = self.agent_picker_candidates();
        let runnable = candidates
            .iter()
            .filter(|agent| agent.runnable_as_root)
            .collect::<Vec<_>>();
        runnable.len() == 1 || runnable.iter().any(|agent| agent.id == self.default_agent)
    }

    pub(super) fn agent_picker_candidates(&self) -> Vec<&AgentDescriptor> {
        let preset = if self.new_session_draft.is_some() {
            self.selected_preset.as_deref()
        } else {
            self.draft
                .as_ref()
                .and_then(|draft| draft.preset.as_deref())
                .or_else(|| {
                    self.selected_session_meta()
                        .and_then(|session| session.creation_selection.preset.as_deref())
                })
        };
        // The agents that cannot run come last
        // (`docs/site/specs/acp-onboarding.md` section 8.2).
        cookie_agent_client_state::acp::picker_order(
            self.agents
                .iter()
                .filter(|agent| {
                    cookie_agent_client_state::acp::listed_in_root_picker(agent, preset)
                })
                .collect(),
        )
        .0
    }

    /// The agent picker's rows: each agent, and an ACP agent several
    /// runtimes offer once for each of them.
    pub(in crate::ui) fn filtered_agent_choices(&self) -> Vec<AgentChoice<'_>> {
        self.filtered_agent_picker_candidates()
            .into_iter()
            .flat_map(|agent| {
                let runtimes = cookie_agent_client_state::acp::runs_on_choices(agent);
                if runtimes.len() > 1 {
                    runtimes
                        .into_iter()
                        .map(|(runtime, _)| AgentChoice {
                            agent,
                            runtime: Some(runtime),
                        })
                        .collect::<Vec<_>>()
                } else {
                    vec![AgentChoice {
                        agent,
                        runtime: None,
                    }]
                }
            })
            .collect()
    }

    pub(in crate::ui) fn filtered_agent_picker_candidates(&self) -> Vec<&AgentDescriptor> {
        self.agent_picker_candidates()
            .into_iter()
            .filter(|agent| agent_matches(agent, self.agent_search.query()))
            .collect()
    }

    pub(super) fn root_agents_for_preset(&self, preset: Option<&str>) -> Vec<&AgentDescriptor> {
        self.agents
            .iter()
            .filter(|agent| {
                agent.runnable_as_root
                    && agent.mode != cookie_agent_protocol::AgentMode::Internal
                    && agent.preset.as_deref() == preset
            })
            .collect()
    }

    pub(in crate::ui) fn preset_names(&self) -> Vec<String> {
        let mut names = self
            .agents
            .iter()
            .filter_map(|agent| agent.preset.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    pub(super) fn selected_preset_label(&self) -> &str {
        self.selected_preset.as_deref().unwrap_or(DEFAULT_PRESET)
    }

    pub(super) fn draft_selection_for_preset(
        &self,
        preset: Option<&str>,
        preferred_agent: Option<&AgentId>,
    ) -> Option<RunSelection> {
        let candidates = self
            .agents
            .iter()
            .filter(|agent| {
                agent.runnable_as_root
                    && agent.mode != cookie_agent_protocol::AgentMode::Internal
                    && agent.preset.as_deref() == preset
            })
            .collect::<Vec<_>>();
        let agent = preferred_agent
            .and_then(|id| candidates.iter().find(|agent| agent.id == *id).copied())
            .or_else(|| {
                candidates
                    .iter()
                    .find(|agent| agent.id == self.default_agent)
                    .copied()
            })
            .or_else(|| candidates.first().copied())?;
        let model = agent
            .resolved_fallback
            .iter()
            .find(|selection| self.selection_is_live(selection))
            .cloned()
            .or_else(|| self.models.first().map(Self::default_model_selection))?;
        Some(RunSelection {
            agent: agent.id.clone(),
            model,
            preset: preset.map(str::to_owned),
            acp_runtime: None,
        })
    }

    /// The new session's selection from the draft project's default agent
    /// and preset, with the agent's own default model
    /// (`docs/site/specs/projects.md` section 4); `None` when the project
    /// names neither, or names an agent that is gone or cannot run as root,
    /// which the status line says.
    pub(super) fn project_draft_selection(&mut self) -> Option<RunSelection> {
        use cookie_agent_client_state::projects::{ProjectAgent, project_agent};
        let project = self.draft_project.as_ref()?;
        let fallback = self.models.first().map(Self::default_model_selection);
        match project_agent(
            project,
            &self.agents,
            &self.default_agent,
            |selection| self.selection_is_live(selection),
            fallback,
        ) {
            ProjectAgent::Unset => None,
            ProjectAgent::Selected(selection) => {
                self.selected_preset = selection.preset.clone();
                Some(selection)
            }
            ProjectAgent::Unavailable(message) => {
                self.status = message;
                None
            }
        }
    }

    pub(in crate::ui) fn default_draft_selection(&self) -> Option<RunSelection> {
        let agents = self.selectable_agents();
        let agent = agents
            .iter()
            .find(|agent| agent.id == self.default_agent)
            .or_else(|| agents.first())?;
        let model = agent
            .resolved_fallback
            .iter()
            .find(|selection| self.selection_is_live(selection))
            .cloned()
            .or_else(|| self.models.first().map(Self::default_model_selection))?;
        Some(RunSelection {
            agent: agent.id.clone(),
            model,
            preset: agent.preset.clone(),
            acp_runtime: None,
        })
    }

    /// The session whose conversation is on screen: the selected one, unless a
    /// new-session draft (`/new`, or the one `cookie` starts on) replaces it
    /// with a fresh, still uncreated session. Selecting a session ends the
    /// draft, so this never hides a session the user just chose.
    pub(in crate::ui) fn viewed_session(&self) -> Option<SessionId> {
        self.selected.filter(|_| self.new_session_draft.is_none())
    }

    /// The metadata of the currently watched session, from the session list
    /// or the delegation tree.
    pub(in crate::ui) fn selected_session_meta(&self) -> Option<&SessionMeta> {
        let session_id = self.selected?;
        self.sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .or_else(|| {
                self.tree
                    .as_ref()
                    .and_then(|tree| find_session(tree, session_id))
            })
    }

    /// True while the watched session is a delegation root. Root sessions may
    /// draft/select any currently root-runnable primary/all agent between
    /// runs; delegated sessions are pinned to their frozen child agent.
    pub(in crate::ui) fn watching_root_session(&self) -> bool {
        self.selected_session_meta()
            .is_none_or(|meta| matches!(meta.origin, cookie_agent_protocol::SessionOrigin::Root))
    }

    /// Agent switching is allowed only for root sessions; delegated
    /// sessions are pinned to their frozen child agent. This gate is
    /// independent of the active run: draft changes affect the next run
    /// only, and active-run attribution stays frozen.
    /// The runtimes the agent picker's choice would run with: the new
    /// session draft's (what `session.create` attaches by default until
    /// `/runtime` edits them: `global` and `local`), else the viewed
    /// session's. An ACP agent runs on the one of them that offers it.
    pub(in crate::ui) fn agent_runtimes(&self) -> Vec<cookie_agent_protocol::RuntimeId> {
        let mut runtimes = Vec::new();
        let mut add = |runtime: &cookie_agent_protocol::RuntimeId| {
            if !runtimes.contains(runtime) {
                runtimes.push(runtime.clone());
            }
        };
        let viewed = self
            .selected
            .filter(|_| self.new_session_draft.is_none())
            .and_then(|session| self.store.sessions.get(&session));
        match (viewed, &self.draft_runtimes) {
            (Some(state), _) => {
                for attachment in state.runtime_attachments.attachments() {
                    add(&attachment.runtime_id);
                }
            }
            (None, Some(entries)) => {
                for entry in entries {
                    add(&entry.request.runtime);
                }
            }
            (None, None) => {
                for id in [
                    cookie_agent_protocol::RuntimeId::GLOBAL,
                    cookie_agent_protocol::RuntimeId::LOCAL,
                ] {
                    if let Ok(id) = cookie_agent_protocol::RuntimeId::new(id) {
                        add(&id);
                    }
                }
            }
        }
        runtimes
    }

    pub(in crate::ui) fn agent_switching_allowed(&self) -> bool {
        self.watching_root_session()
    }

    /// Model draft changes are allowed whenever a draft exists — for
    /// delegated sessions within their frozen agent's persisted suffix.
    /// This gate is independent of the active run.
    /// Whether the draft's model is an ACP agent's synthetic one.
    pub(in crate::ui) fn draft_is_acp(&self) -> bool {
        self.new_session_draft
            .as_ref()
            .or(self.draft.as_ref())
            .is_some_and(|draft| cookie_agent_client_state::acp::is_acp_model(&draft.model))
    }

    pub(in crate::ui) fn model_selection_allowed(&self) -> bool {
        self.new_session_draft.is_some() || self.draft.is_some()
    }

    /// The frozen child agent a delegated session is pinned to, and the
    /// non-color reason the selector stays disabled.
    pub(in crate::ui) fn delegated_pin_reason(&self) -> Option<String> {
        let meta = self.selected_session_meta()?;
        if matches!(meta.origin, cookie_agent_protocol::SessionOrigin::Root) {
            return None;
        }
        Some(format!(
            "delegated session pinned to frozen child agent {}",
            meta.creation_selection.agent
        ))
    }

    /// Open a draft selector modal when allowed; otherwise surface the exact
    /// non-color reason it stays disabled. Agent switching is root-only;
    /// model selection stays available for delegated sessions inside their
    /// frozen agent's fallback chain. Neither is run-gated: drafts
    /// affect the next run only.
    pub(in crate::ui) fn open_selection_modal(&mut self, modal: Modal) {
        match modal {
            Modal::Agents
                if self.new_session_draft.is_none() && !self.agent_switching_allowed() =>
            {
                self.status = self
                    .delegated_pin_reason()
                    .unwrap_or_else(|| "agent switching requires a root session".into());
            }
            // An ACP agent chooses its own model: the values of its model
            // option.
            Modal::Models if self.draft_is_acp() => self.open_agent_model_picker(false),
            Modal::Models if !self.model_selection_allowed() => {
                self.status = if self.runtime.is_empty() {
                    EMPTY_RUNTIME_GUIDANCE.into()
                } else {
                    "no draft model is available for this session".into()
                };
            }
            _ => {
                match modal {
                    Modal::Agents => {
                        self.agent_search.reset();
                        let active_agent = self
                            .new_session_draft
                            .as_ref()
                            .or(self.draft.as_ref())
                            .map(|draft| &draft.agent);
                        // The current agent's row: its runtime's, for one
                        // several runtimes offer.
                        let runtime = self.runs_on_label();
                        let row = active_agent
                            .and_then(|agent| {
                                self.filtered_agent_choices().iter().position(|choice| {
                                    &choice.agent.id == agent
                                        && (choice.runtime.is_none() || choice.runtime == runtime)
                                })
                            })
                            .unwrap_or(0);
                        self.picker_state.select(Some(row));
                    }
                    Modal::Models => {
                        self.model_search.reset();
                        self.picker_state.select(Some(0));
                    }
                    _ => {
                        self.picker_state.select(Some(0));
                    }
                }
                self.modal = modal;
            }
        }
    }

    /// Revalidate a root draft against the current coherent descriptors while
    /// retaining every still-valid agent/model/variant choice. The producing
    /// agent of an active run is never reinterpreted.
    pub(in crate::ui) fn revalidate_draft(&mut self) {
        if !self.agent_switching_allowed() {
            return;
        }
        let Some(mut draft) = self.draft.clone() else {
            self.draft = self.default_draft_selection();
            return;
        };
        if !self.agents.iter().any(|agent| {
            agent.runnable_as_root && agent.id == draft.agent && agent.preset == draft.preset
        }) {
            self.draft = self.default_draft_selection();
            return;
        }
        let Some(descriptor) = self.model_descriptor(&draft.model.model) else {
            draft.model = self
                .preferred_model_for_agent(&draft.agent, draft.preset.as_deref())
                .or_else(|| self.models.first().map(Self::default_model_selection))
                .unwrap_or(draft.model);
            self.draft = Some(draft);
            return;
        };
        if !Self::variant_is_valid(descriptor, draft.model.variant.as_ref()) {
            draft.model.variant = descriptor.default_variant.clone();
        }
        self.draft = Some(draft);
    }

    pub(super) fn revalidate_new_session_draft(&mut self) {
        let Some(mut draft) = self.new_session_draft.clone() else {
            return;
        };
        let Some(agent) = self.agents.iter().find(|agent| {
            agent.runnable_as_root
                && agent.mode != cookie_agent_protocol::AgentMode::Internal
                && agent.id == draft.agent
                && agent.preset == draft.preset
        }) else {
            let preset = self
                .selected_preset
                .as_deref()
                .filter(|preset| self.preset_names().iter().any(|name| name == preset));
            self.new_session_draft = self.draft_selection_for_preset(preset, None);
            self.selected_preset = self
                .new_session_draft
                .as_ref()
                .and_then(|draft| draft.preset.clone());
            return;
        };
        if let Some(descriptor) = self.model_descriptor(&draft.model.model) {
            if !Self::variant_is_valid(descriptor, draft.model.variant.as_ref()) {
                draft.model.variant = descriptor.default_variant.clone();
            }
        } else {
            let Some(model) = agent
                .resolved_fallback
                .iter()
                .find(|selection| self.selection_is_live(selection))
                .cloned()
                .or_else(|| self.models.first().map(Self::default_model_selection))
            else {
                self.new_session_draft = None;
                self.selected_preset = None;
                return;
            };
            draft.model = model;
        }
        self.selected_preset = draft.preset.clone();
        self.new_session_draft = Some(draft);
    }

    pub(in crate::ui) fn validated_draft_selection(&mut self) -> Option<RunSelection> {
        self.draft.as_ref()?;
        self.revalidate_draft();
        self.draft.clone()
    }

    pub(super) fn setup_status(&self) -> String {
        if self.runtime.is_empty() {
            return EMPTY_RUNTIME_GUIDANCE.into();
        }
        if self.runtime.phase() == RuntimePhase::Loading {
            return "loading runtime snapshot".into();
        }
        if self.runtime.phase() == RuntimePhase::ErrorRetry {
            return self
                .runtime
                .durable_explanation()
                .unwrap_or("runtime snapshot unavailable; retry")
                .into();
        }
        if self.agents.is_empty() {
            "No agents are configured; no session was created. Add an agent document, then restart or connect a provider."
                .into()
        } else {
            "No root-runnable agent is available; no session was created. Connect a provider for unresolved models or enable an agent with its own fallback chain."
                .into()
        }
    }

    pub(super) fn model_descriptor(&self, key: &ModelKey) -> Option<&AvailableModelDescriptor> {
        self.models.iter().find(|model| &model.key == key)
    }

    pub(super) fn default_model_selection(descriptor: &AvailableModelDescriptor) -> ModelSelection {
        ModelSelection {
            model: descriptor.key.clone(),
            variant: descriptor.default_variant.clone(),
        }
    }

    pub(super) fn variant_is_valid(
        descriptor: &AvailableModelDescriptor,
        variant: Option<&VariantId>,
    ) -> bool {
        variant.is_none_or(|variant| {
            descriptor
                .variants
                .iter()
                .any(|candidate| candidate.id == *variant)
        })
    }

    /// Whether `selection` can run now: a model of the catalog, or the
    /// synthetic model of an ACP agent the daemon lists, which is in no
    /// catalog (the agent chooses its own model).
    pub(super) fn selection_is_live(&self, selection: &ModelSelection) -> bool {
        self.model_descriptor(&selection.model)
            .is_some_and(|descriptor| {
                Self::variant_is_valid(descriptor, selection.variant.as_ref())
            })
            || (cookie_agent_client_state::acp::is_acp_model(selection)
                && self.agents.iter().any(|agent| {
                    cookie_agent_client_state::acp::acp_model(agent).as_ref() == Some(selection)
                }))
    }

    pub(super) fn preferred_model_for_agent(
        &self,
        agent: &AgentId,
        preset: Option<&str>,
    ) -> Option<ModelSelection> {
        self.agents
            .iter()
            .find(|candidate| candidate.id == *agent && candidate.preset.as_deref() == preset)
            .and_then(|descriptor| {
                descriptor
                    .resolved_fallback
                    .iter()
                    .find(|selection| self.selection_is_live(selection))
                    .cloned()
            })
    }

    /// The models the watched delegated session may run on, in the order
    /// its next run falls back along them: its current model, then its
    /// agent's current list; or, when its agent names none, the models it
    /// inherited (`docs/site/specs/session-setup.md` decision 4).
    pub(super) fn delegated_models(&self) -> Option<Vec<ModelSelection>> {
        if self.watching_root_session() {
            return None;
        }
        let state = self.store.sessions.get(&self.selected?)?;
        let selection = state.selection().or_else(|| {
            self.selected_session_meta()
                .map(|meta| &meta.creation_selection)
        })?;
        let list = self
            .agents
            .iter()
            .find(|agent| agent.id == selection.agent)
            .map(|agent| agent.resolved_fallback.clone())
            .filter(|list| !list.is_empty());
        Some(match list {
            Some(list) => cookie_agent_protocol::model_first(&selection.model, list),
            None => state.inherited_models.clone(),
        })
    }

    /// The exact variant selection for a model of the delegated session's
    /// list.
    pub(super) fn delegated_model_selection(&self, model: &ModelKey) -> Option<ModelSelection> {
        self.delegated_models().and_then(|chain| {
            chain
                .into_iter()
                .find(|selection| &selection.model == model)
        })
    }

    /// Models listed for the draft: every coherent global descriptor for root
    /// sessions; the session's list ([`Self::delegated_models`]) for
    /// delegated sessions.
    pub(in crate::ui) fn draft_models(&self) -> Vec<ModelSelection> {
        // Onboarding chooses among every available model, whatever the
        // session on screen.
        if self.onboarding.picking.is_some() {
            return self
                .models
                .iter()
                .map(Self::default_model_selection)
                .collect();
        }
        if self.new_session_draft.is_none() && !self.watching_root_session() {
            return self.delegated_models().unwrap_or_default();
        }
        let draft = self.new_session_draft.as_ref().or(self.draft.as_ref());
        self.models
            .iter()
            .map(|descriptor| {
                draft
                    .filter(|draft| draft.model.model == descriptor.key)
                    .map_or_else(
                        || Self::default_model_selection(descriptor),
                        |draft| draft.model.clone(),
                    )
            })
            .collect()
    }

    /// Configured providers' unavailable models matching the model search,
    /// listed after the selectable models but never selectable. Delegated
    /// sessions only ever offer their own list, so they list none.
    pub(in crate::ui) fn filtered_unavailable_models(
        &self,
    ) -> Vec<(
        &cookie_agent_protocol::ProviderId,
        &cookie_agent_protocol::UnavailableModelDescriptor,
    )> {
        if self.onboarding.picking.is_none()
            && self.new_session_draft.is_none()
            && !self.watching_root_session()
        {
            return Vec::new();
        }
        let query = self.model_search.query().trim().to_lowercase();
        self.providers
            .iter()
            .flat_map(|provider| {
                provider
                    .unavailable_models
                    .iter()
                    .map(move |model| (&provider.id, model))
            })
            .filter(|(provider, model)| {
                query.is_empty()
                    || model.display_name.as_str().to_lowercase().contains(&query)
                    || format!("{provider}/{}", model.id)
                        .to_lowercase()
                        .contains(&query)
            })
            .collect()
    }

    pub(in crate::ui) fn filtered_draft_models(&self) -> Vec<ModelSelection> {
        self.draft_models()
            .into_iter()
            .filter(|selection| {
                model_matches(
                    selection,
                    self.model_descriptor(&selection.model),
                    self.model_search.query(),
                )
            })
            .collect()
    }

    /// Variant cycle for the selected draft model. Root order is exact base,
    /// then the descriptor's declared named-variant order. Delegated sessions
    /// expose only their exact persisted selection, so cycling cannot escape
    /// the suffix.
    pub(in crate::ui) fn draft_variants(&self) -> Vec<Option<VariantId>> {
        let Some(draft) = self.new_session_draft.as_ref().or(self.draft.as_ref()) else {
            return Vec::new();
        };
        self.variants_for(&draft.model.model)
    }

    /// The variant choices for `model` in the current draft context, in
    /// [`Self::draft_variants`] order.
    pub(in crate::ui) fn variants_for(&self, model: &ModelKey) -> Vec<Option<VariantId>> {
        if self.onboarding.picking.is_none()
            && self.new_session_draft.is_none()
            && !self.watching_root_session()
        {
            return self
                .delegated_model_selection(model)
                .map(|selection| vec![selection.variant])
                .unwrap_or_default();
        }
        let mut variants = vec![None];
        if let Some(descriptor) = self.model_descriptor(model) {
            let mut named = descriptor
                .variants
                .iter()
                .map(|variant| variant.id.clone())
                .collect::<Vec<_>>();
            named.sort();
            let mut declared = descriptor.variant_order.clone();
            let mut declared_sorted = declared.clone();
            declared_sorted.sort();
            if declared_sorted != named {
                declared = named;
            }
            variants.extend(declared.into_iter().map(Some));
        }
        variants
    }

    /// The producing agent of the active run, frozen by the accepted
    /// `RunStarted` event. Draft changes never alter it.
    pub(in crate::ui) fn active_run_agent(&self) -> Option<&AgentId> {
        let session_id = self.selected?;
        self.store
            .sessions
            .get(&session_id)
            .filter(|state| state.active_run.is_some())
            .and_then(|state| state.run_agent.as_ref())
    }

    pub(in crate::ui) fn set_draft_agent(&mut self, agent: AgentId) {
        let targets_new_session = self.new_session_draft.is_some();
        let current = if targets_new_session {
            self.new_session_draft.as_ref()
        } else {
            self.draft.as_ref()
        };
        let preset = current.and_then(|draft| draft.preset.as_deref());
        let Some(descriptor) = self.agents.iter().find(|candidate| {
            candidate.id == agent
                && candidate.runnable_as_root
                && candidate.preset.as_deref() == preset
        }) else {
            return;
        };
        let model = descriptor
            .resolved_fallback
            .iter()
            .find(|selection| self.selection_is_live(selection))
            .cloned()
            .or_else(|| self.models.first().map(Self::default_model_selection));
        let Some(model) = model else {
            return;
        };
        // With no attached runtime offering it, an ACP agent runs where it
        // can, which the daemon attaches.
        let attached = self.agent_runtimes();
        let acp_runtime = matches!(
            cookie_agent_client_state::acp::placement(descriptor, &attached, None),
            Some(cookie_agent_client_state::acp::AcpPlacement::NeedsOneOf(_))
        )
        .then(|| cookie_agent_client_state::acp::default_runtime(descriptor, &attached))
        .flatten();
        let selection = RunSelection {
            agent,
            model,
            preset: descriptor.preset.clone(),
            acp_runtime,
        };
        if targets_new_session {
            self.status = format!("New session agent: {}", draft_title(&selection));
            self.new_session_draft = Some(selection);
        } else {
            self.draft = Some(selection);
            self.set_draft_reset_intent(true);
            self.status = self.draft_status("Draft run agent");
            self.publish_draft_selection();
        }
    }

    /// Shares the draft as the session's model selection once it settles,
    /// so every client's draft follows this pick. Cycling through agents or
    /// variants publishes only where it stops.
    pub(in crate::ui) fn publish_draft_selection(&mut self) {
        if self.new_session_draft.is_some() {
            return;
        }
        let (Some(session_id), Some(selection)) = (self.selected, self.draft.clone()) else {
            return;
        };
        let generation = self.draft_publish.schedule();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            tokio::time::sleep(DRAFT_PUBLISH_DELAY).await;
            let _ = updates.send(RpcUpdate::PublishDraft {
                session_id,
                generation,
                selection: Box::new(selection),
            });
        });
    }

    pub(super) fn finish_draft_publish(
        &mut self,
        session_id: SessionId,
        generation: u64,
        selection: RunSelection,
    ) {
        // Catalog revalidation can replace an invalid local draft without
        // a user pick. Never publish its fallback on behalf of the old pick.
        if !self.draft_publish.is_current(generation)
            || self.selected != Some(session_id)
            || self.draft.as_ref() != Some(&selection)
        {
            return;
        }
        self.draft_publish.sent(selection.clone());
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            if let Err(error) = client
                .select_model(cookie_agent_protocol::SessionSelectModelParams {
                    session: session_id,
                    selection,
                })
                .await
            {
                let _ = updates.send(RpcUpdate::Status(format!(
                    "model selection not shared with other clients: {error}"
                )));
            }
        });
    }

    pub(in crate::ui) fn set_draft_model(&mut self, model: ModelKey) {
        let targets_new_session = self.new_session_draft.is_some();
        let Some(draft) = self
            .new_session_draft
            .as_ref()
            .or(self.draft.as_ref())
            .cloned()
        else {
            return;
        };
        if draft.model.model == model {
            if (targets_new_session || self.watching_root_session())
                && draft.model.variant.is_none()
                && let Some(selection) = self
                    .model_descriptor(&model)
                    .map(Self::default_model_selection)
            {
                let updated = RunSelection {
                    agent: draft.agent,
                    model: selection,
                    preset: draft.preset,
                    acp_runtime: None,
                };
                if targets_new_session {
                    self.new_session_draft = Some(updated);
                } else {
                    self.draft = Some(updated);
                }
            }
            if !targets_new_session {
                self.set_draft_reset_intent(true);
            }
            self.status = self.draft_status("Draft run model");
            self.publish_draft_selection();
            return;
        }
        // Delegated sessions resolve only against their list; root sessions
        // use the complete live catalog and select the chosen model's
        // resolved default variant.
        let selection = if targets_new_session
            || self.watching_root_session()
            || self.selected.is_none()
            || self.delegated_model_selection(&draft.model.model).is_none()
            || self
                .agents
                .iter()
                .find(|agent| agent.id == draft.agent)
                .is_some_and(|agent| {
                    agent
                        .resolved_fallback
                        .iter()
                        .any(|candidate| candidate.model == model)
                }) {
            self.model_descriptor(&model)
                .map(Self::default_model_selection)
        } else {
            self.delegated_model_selection(&model)
        };
        let Some(selection) = selection else {
            self.status = format!("model {model} is not available for agent {}", draft.agent);
            return;
        };
        let updated = RunSelection {
            agent: draft.agent,
            model: selection,
            preset: draft.preset,
            acp_runtime: None,
        };
        if targets_new_session {
            self.new_session_draft = Some(updated);
        } else {
            self.draft = Some(updated);
        }
        if !targets_new_session {
            self.set_draft_reset_intent(true);
        }
        self.status = self.draft_status("Draft run model");
        self.publish_draft_selection();
    }

    pub(in crate::ui) fn set_draft_variant(&mut self, variant: Option<VariantId>) {
        let targets_new_session = self.new_session_draft.is_some();
        let Some(draft) = self
            .new_session_draft
            .as_ref()
            .or(self.draft.as_ref())
            .cloned()
        else {
            return;
        };
        if !targets_new_session
            && !self.watching_root_session()
            && self
                .delegated_model_selection(&draft.model.model)
                .is_none_or(|selection| selection.variant != variant)
        {
            return;
        }
        let updated = RunSelection {
            agent: draft.agent,
            model: ModelSelection {
                model: draft.model.model,
                variant,
            },
            preset: draft.preset,
            acp_runtime: None,
        };
        if targets_new_session {
            self.new_session_draft = Some(updated);
        } else {
            self.draft = Some(updated);
        }
        if !targets_new_session {
            self.set_draft_reset_intent(true);
        }
        self.status = self.draft_status("Draft run variant");
        self.publish_draft_selection();
    }

    pub(in crate::ui) fn cycle_draft_variant(&mut self) {
        // An ACP agent's variant is its effort option.
        if self.draft_is_acp() {
            self.cycle_agent_effort();
            return;
        }
        let variants = self.draft_variants();
        if variants.len() <= 1 {
            return;
        }
        let Some(current) = self
            .new_session_draft
            .as_ref()
            .or(self.draft.as_ref())
            .map(|draft| draft.model.variant.clone())
        else {
            return;
        };
        let index = variants
            .iter()
            .position(|variant| *variant == current)
            .unwrap_or(0);
        self.set_draft_variant(variants[(index + 1) % variants.len()].clone());
    }

    pub(super) fn cycle_event_level_filter(&mut self) {
        self.tui_config.minimum_event_level = match self.tui_config.minimum_event_level {
            crate::state::EventLevel::Debug => crate::state::EventLevel::Info,
            crate::state::EventLevel::Info => crate::state::EventLevel::Warning,
            crate::state::EventLevel::Warning => crate::state::EventLevel::Error,
            crate::state::EventLevel::Error => crate::state::EventLevel::Debug,
        };
        self.status = format!(
            "Event level: {}",
            self.tui_config.minimum_event_level.name()
        );
    }

    pub(super) fn permission_mode_root(&self, session_id: SessionId) -> SessionId {
        let meta = self
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .or_else(|| {
                self.tree
                    .as_ref()
                    .and_then(|tree| find_session(tree, session_id))
            });
        match meta.map(|meta| &meta.origin) {
            Some(cookie_agent_protocol::SessionOrigin::Delegated {
                root_session_id, ..
            }) => *root_session_id,
            _ => session_id,
        }
    }

    pub(super) fn permission_mode(&self, session_id: SessionId) -> PermissionMode {
        let root = self.permission_mode_root(session_id);
        self.permission_modes
            .get(&root)
            .copied()
            .unwrap_or_default()
    }

    pub(super) fn next_permission_mode_generation(&mut self, session_id: SessionId) -> u64 {
        let generation = self
            .permission_mode_generations
            .entry(session_id)
            .or_default();
        *generation = generation.wrapping_add(1);
        *generation
    }

    /// The mode the bottom bar shows: the new-session draft's while one is
    /// open, else the selected session tree's.
    pub(super) fn displayed_permission_mode(&self) -> PermissionMode {
        if self.new_session_draft.is_some() {
            return self
                .draft_permissions
                .mode
                .unwrap_or_else(|| self.client.default_permission_mode());
        }
        self.selected
            .map(|session_id| self.permission_mode(session_id))
            .unwrap_or_default()
    }

    /// The mode option of the ACP agent the bottom bar is about: in its
    /// session, the agent's mode is the permission mode
    /// (`docs/site/specs/acp-permissions.md` section 4).
    pub(super) fn agent_mode(&self) -> Option<cookie_agent_protocol::AcpConfigOption> {
        self.draft_acp_agent()?;
        cookie_agent_client_state::acp::mode_option(&self.agent_options()).cloned()
    }

    pub(super) fn cycle_permission_mode(&mut self) {
        // An ACP agent's harness decides what it asks: `m` cycles its mode.
        if let Some(option) = self.agent_mode() {
            let Some(next) = cookie_agent_client_state::acp::next_value(&option).cloned() else {
                self.status = format!("the agent offers no other {}", option.name.to_lowercase());
                return;
            };
            let label = format!("{}: {}", option.name, next.name);
            self.choose_agent_option_value(option.id.clone(), next.value, label);
            return;
        }
        self.set_permission_mode(next_permission_mode(self.displayed_permission_mode()));
    }

    /// Sets the permission mode of the session shown, or holds it for the
    /// new session's draft.
    pub(super) fn set_permission_mode(&mut self, mode: PermissionMode) {
        let name = cookie_agent_client_state::permission_modes::mode_name(mode);
        if self.new_session_draft.is_some() {
            // The draft has no session yet: hold the mode for creation.
            self.draft_permissions.mode = Some(mode);
            self.status = format!("Permission mode: {name} — applies when the new session starts");
            return;
        }
        let Some(selected) = self.selected else {
            return;
        };
        let session_id = self.permission_mode_root(selected);
        let generation = self.next_permission_mode_generation(session_id);
        self.permission_modes.insert(session_id, mode);
        self.status = format!(
            "Permission mode: {name} — applies to subsequent approvals in this session tree"
        );
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .set_permission_mode(SessionSetPermissionModeParams {
                    session: session_id,
                    mode,
                })
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::PermissionModeMutationFinished {
                session_id,
                generation,
                result,
            });
        });
    }

    pub(super) fn draft_status(&self, action: &str) -> String {
        let Some(draft) = self.new_session_draft.as_ref().or(self.draft.as_ref()) else {
            return "no draft selection".into();
        };
        let preset = draft.preset.as_deref().unwrap_or(DEFAULT_PRESET);
        if self.new_session_draft.is_none() && self.active_run_agent().is_some() {
            format!(
                "{action}: {} · preset {preset}; applies to the next run — the active run is unchanged",
                draft_title(draft),
            )
        } else {
            format!("{action}: {} · preset {preset}", draft_title(draft))
        }
    }

    pub(in crate::ui) fn cycle_agent(&mut self, backward: bool) {
        if self.new_session_draft.is_none() && !self.agent_switching_allowed() {
            self.status = self
                .delegated_pin_reason()
                .unwrap_or_else(|| "agent switching requires a root session".into());
            return;
        }
        let selectable = self
            .agent_picker_candidates()
            .into_iter()
            .map(|agent| agent.id.clone())
            .collect::<Vec<_>>();
        if selectable.is_empty() {
            self.status = "no root-runnable agent is available".into();
            return;
        }
        let current = self
            .new_session_draft
            .as_ref()
            .or(self.draft.as_ref())
            .map(|draft| draft.agent.clone());
        let index = current.and_then(|id| selectable.iter().position(|agent| *agent == id));
        let next = match (index, backward) {
            (Some(index), true) => (index + selectable.len() - 1) % selectable.len(),
            (Some(index), false) => (index + 1) % selectable.len(),
            (None, true) => selectable.len() - 1,
            (None, false) => 0,
        };
        self.set_draft_agent(selectable[next].clone());
    }

    /// A fingerprint of everything [`Self::descendant_events`] reads for
    /// `viewed`: each strict descendant's rows at or above the level — their
    /// identity, level, text, repeats, and time — and the label they carry.
    /// Equal fingerprints mean equal rows, so the view keeps them instead of
    /// rebuilding them whenever a descendant streams a reply.
    pub(in crate::ui) fn descendant_events_key(
        &self,
        viewed: SessionId,
        minimum_level: EventLevel,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        fn walk(
            app: &App,
            node: &SessionTree,
            viewed: SessionId,
            minimum_level: EventLevel,
            hasher: &mut impl Hasher,
        ) {
            let meta = &node.session;
            if meta.session_id != viewed {
                meta.session_id.hash(hasher);
                if let Some(state) = app.store.sessions.get(&meta.session_id) {
                    for item in &state.transcript {
                        if let TranscriptItem::Event {
                            id,
                            level,
                            text,
                            repeat,
                            ..
                        } = item
                            && *level >= minimum_level
                        {
                            (id, *level as u8, text, repeat, state.item_time(*id)).hash(hasher);
                        }
                    }
                }
                match &meta.title {
                    Some(title) => title.to_string().hash(hasher),
                    None => meta.creation_selection.agent.to_string().hash(hasher),
                }
                short_id(meta).hash(hasher);
            }
            for child in &node.children {
                walk(app, child, viewed, minimum_level, hasher);
            }
        }
        let minimum_level = minimum_level.max(EventLevel::Warning);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (viewed, minimum_level as u8).hash(&mut hasher);
        if let Some(node) = self.tree.as_ref().and_then(|tree| find_node(tree, viewed)) {
            walk(self, node, viewed, minimum_level, &mut hasher);
        }
        hasher.finish()
    }

    /// Warning and error rows from strict descendants of the viewed session
    /// at or above `minimum_level`, attributed to their owning session and
    /// paired with the durable time of the row, oldest first, so the
    /// transcript can splice them at their chronological position in the
    /// viewed conversation. Ownership stays durable in the child's own
    /// projection; this is a read-only aggregate for the current view.
    /// Debug and Info rows stay in the child: they are its own lifecycle
    /// chatter.
    pub(in crate::ui) fn descendant_events(
        &self,
        viewed: SessionId,
        minimum_level: EventLevel,
    ) -> Vec<DescendantEvent> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let Some(node) = find_node(tree, viewed) else {
            return Vec::new();
        };
        let minimum_level = minimum_level.max(EventLevel::Warning);
        let mut members = Vec::new();
        collect_subtree_sessions(node, &mut members);
        let mut events = Vec::new();
        for meta in members.into_iter().filter(|meta| meta.session_id != viewed) {
            let Some(state) = self.store.sessions.get(&meta.session_id) else {
                continue;
            };
            let source = meta
                .title
                .as_ref()
                .map(SessionTitle::to_string)
                .unwrap_or_else(|| meta.creation_selection.agent.to_string());
            for item in &state.transcript {
                if let TranscriptItem::Event {
                    id,
                    level,
                    text,
                    repeat,
                    ..
                } = item
                    && *level >= minimum_level
                {
                    // Pre-date rows (from before insertion times were tracked)
                    // keep their historical bottom-of-transcript position by
                    // sorting after every anchored item.
                    events.push(DescendantEvent {
                        time: state.item_time(item.id()).unwrap_or(jiff::Timestamp::MAX),
                        session: meta.session_id,
                        item: *id,
                        level: *level,
                        text: format!("from {source} ({}): {text}", short_id(&meta)),
                        repeat: *repeat,
                    });
                }
            }
        }
        // Stable, so one session's rows with equal times keep their order.
        events.sort_by_key(|event| event.time);
        events
    }
}

/// One descendant session's warning or error row, aggregated into the view
/// of an ancestor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct DescendantEvent {
    /// Durable time of the row in its own session.
    pub(in crate::ui) time: jiff::Timestamp,
    /// The session that owns the row, and the row's item id there.
    pub(in crate::ui) session: SessionId,
    pub(in crate::ui) item: u64,
    pub(in crate::ui) level: EventLevel,
    /// Row text, prefixed with its source session.
    pub(in crate::ui) text: String,
    /// Repeats folded into the row.
    pub(in crate::ui) repeat: u32,
}

use cookie_agent_client_state::session_actions::next_permission_mode;

/// One row of the agent picker: an agent, and for an ACP agent several
/// runtimes offer, the runtime the row runs it on.
pub(in crate::ui) struct AgentChoice<'a> {
    pub(in crate::ui) agent: &'a AgentDescriptor,
    pub(in crate::ui) runtime: Option<cookie_agent_protocol::RuntimeId>,
}
