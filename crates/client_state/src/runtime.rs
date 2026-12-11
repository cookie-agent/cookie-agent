//! Coherent protocol-10 runtime snapshot state machine.

use cookie_agent_protocol::{
    CatalogRefreshOutcome, CatalogRefreshResult, CatalogSource, ModelCatalogView,
    ProviderConfigurationState, RuntimeChangedNotification, ViewRevision,
};

pub const EMPTY_RUNTIME_GUIDANCE: &str = "type /connect to continue";

/// A status line containing only safe, per-source refresh outcomes.
#[must_use]
pub fn catalog_refresh_status(result: &CatalogRefreshResult) -> String {
    use CatalogRefreshOutcome::{Skipped, Unavailable, Unchanged};

    if result.models_dev == Unchanged && matches!(result.chatgpt, Unchanged | Skipped) {
        return "Models are up to date".into();
    }

    fn label(outcome: CatalogRefreshOutcome) -> &'static str {
        match outcome {
            CatalogRefreshOutcome::Changed => "updated",
            CatalogRefreshOutcome::Unchanged => "unchanged",
            CatalogRefreshOutcome::Skipped => "not checked",
            CatalogRefreshOutcome::Unavailable => "unavailable",
            CatalogRefreshOutcome::Unknown => "unknown result",
        }
    }

    let models_dev = if result.models_dev == Unavailable {
        "unavailable (using current catalog)"
    } else {
        label(result.models_dev)
    };
    let chatgpt = if result.chatgpt == Unavailable {
        "unavailable (keeping any saved models)"
    } else {
        label(result.chatgpt)
    };
    format!("models.dev {models_dev}; ChatGPT {chatgpt}")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimePhase {
    Loading,
    Empty,
    Ready,
    Stale,
    Bootstrap,
    ErrorRetry,
}

#[derive(Clone, Debug)]
pub struct RuntimeState {
    snapshot: Option<ModelCatalogView>,
    phase: RuntimePhase,
    durable_explanation: Option<String>,
    model_names: super::ModelDisplayNames,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            snapshot: None,
            phase: RuntimePhase::Loading,
            durable_explanation: None,
            model_names: super::ModelDisplayNames::default(),
        }
    }
}

impl RuntimeState {
    pub fn snapshot(&self) -> Option<&ModelCatalogView> {
        self.snapshot.as_ref()
    }

    pub const fn phase(&self) -> RuntimePhase {
        self.phase
    }

    /// Display names of the installed snapshot's models, for labels only.
    pub const fn model_names(&self) -> &super::ModelDisplayNames {
        &self.model_names
    }

    pub fn durable_explanation(&self) -> Option<&str> {
        self.durable_explanation.as_deref()
    }

    pub fn revision(&self) -> Option<&ViewRevision> {
        self.snapshot.as_ref().map(|snapshot| &snapshot.revision)
    }

    pub fn is_empty(&self) -> bool {
        self.phase == RuntimePhase::Empty
    }

    pub fn install_initial(&mut self, snapshot: ModelCatalogView) {
        if self.snapshot.is_none() {
            self.install(snapshot);
        }
    }

    /// Install an operation response only if no newer runtime was installed
    /// while that operation was in flight.
    pub fn install_response(
        &mut self,
        baseline: Option<&ViewRevision>,
        snapshot: ModelCatalogView,
    ) -> bool {
        if self.revision() == Some(&snapshot.revision) {
            return false;
        }
        if self.revision() != baseline {
            return false;
        }
        self.install(snapshot);
        true
    }

    /// Install a snapshot fetched from `runtime.snapshot`. It is the daemon's
    /// current runtime, so it replaces whatever the notification chain
    /// installed; only an identical revision is skipped.
    pub fn install_current(&mut self, snapshot: ModelCatalogView) -> bool {
        if self.revision() == Some(&snapshot.revision) {
            return false;
        }
        self.install(snapshot);
        true
    }

    /// Runtime notifications form a predecessor-linked monotonic stream.
    /// Duplicate and stale/out-of-order notifications never replace the
    /// currently installed coherent snapshot.
    pub fn apply_notification(&mut self, changed: RuntimeChangedNotification) -> bool {
        if self.revision() == Some(&changed.snapshot.revision) {
            return false;
        }
        if let Some(current) = self.revision()
            && changed.previous_revision.as_ref() != Some(current)
        {
            return false;
        }
        self.install(changed.snapshot);
        true
    }

    pub fn set_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.durable_explanation = Some(error);
        if self.snapshot.is_none() {
            self.phase = RuntimePhase::ErrorRetry;
        }
    }

    fn install(&mut self, snapshot: ModelCatalogView) {
        // An ACP agent needs no model of cookie's: one that a session can
        // start with is enough to go on.
        let empty = snapshot.models.is_empty()
            && !snapshot
                .agents
                .iter()
                .any(|agent| crate::acp::is_acp(agent) && agent.enabled && agent.runnable_as_root);
        let (phase, explanation) = if empty {
            (
                RuntimePhase::Empty,
                catalog_explanation(&snapshot).or_else(|| unusable_providers(&snapshot)),
            )
        } else if snapshot.catalog.source == CatalogSource::Bootstrap {
            (
                RuntimePhase::Bootstrap,
                Some("Using bundled bootstrap catalog; provider and model availability may be limited.".into()),
            )
        } else if snapshot.catalog.stale {
            (RuntimePhase::Stale, catalog_explanation(&snapshot))
        } else {
            (RuntimePhase::Ready, None)
        };
        self.model_names.update(&snapshot);
        self.snapshot = Some(snapshot);
        self.phase = phase;
        self.durable_explanation = explanation;
    }
}

fn catalog_explanation(snapshot: &ModelCatalogView) -> Option<String> {
    if snapshot.catalog.source == CatalogSource::Bootstrap {
        return Some(
            "Using bundled bootstrap catalog; provider and model availability may be limited."
                .into(),
        );
    }
    snapshot.catalog.last_error.as_ref().map(|error| {
        format!(
            "Using stale catalog cache after {} at {}: {}",
            error.code, error.time, error.message
        )
    })
}

/// Names configured providers that yield no usable models, so an empty
/// runtime says why instead of only "No models are available".
fn unusable_providers(snapshot: &ModelCatalogView) -> Option<String> {
    let names = snapshot
        .providers
        .iter()
        .filter(|provider| {
            (provider.configuration != ProviderConfigurationState::Unconfigured
                || provider.durable_connection.is_some())
                && provider.model_counts.available == 0
                && provider.model_counts.unavailable() > 0
        })
        .map(|provider| {
            format!(
                "{} ({} unavailable)",
                provider.id,
                provider.model_counts.unavailable()
            )
        })
        .collect::<Vec<_>>();
    (!names.is_empty()).then(|| {
        format!(
            "No usable models from {}; /connect details list the reasons",
            names.join(", ")
        )
    })
}

/// The agent a new session starts with when nothing else chooses one: the
/// daemon's `[agents] default` from its catalog view, else `primary`, the
/// default of a daemon too old to send one.
#[must_use]
pub fn default_agent_id(
    default_agent: Option<&cookie_agent_protocol::AgentId>,
) -> cookie_agent_protocol::AgentId {
    default_agent.cloned().unwrap_or_else(|| {
        cookie_agent_protocol::AgentId::new("primary").expect("a valid agent ID")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_refresh_status_treats_no_chatgpt_sign_in_as_normal() {
        use CatalogRefreshOutcome::{Skipped, Unchanged};
        let status = |chatgpt| {
            catalog_refresh_status(&CatalogRefreshResult {
                models_dev: Unchanged,
                chatgpt,
            })
        };
        let unchanged = status(Unchanged);
        assert_eq!(unchanged, status(Skipped));
        assert!(!unchanged.contains("ChatGPT"));
    }

    #[test]
    fn catalog_refresh_status_attributes_partial_failures_to_their_sources() {
        use CatalogRefreshOutcome::{Changed, Skipped, Unavailable};
        let status = |models_dev, chatgpt| {
            catalog_refresh_status(&CatalogRefreshResult {
                models_dev,
                chatgpt,
            })
        };
        let models_failed = status(Unavailable, Changed);
        let chatgpt_failed = status(Changed, Unavailable);
        let both_failed = status(Unavailable, Unavailable);
        let skipped_chatgpt = status(Unavailable, Skipped);
        let (models_dev, chatgpt) = both_failed.split_once(';').expect("per-source statuses");
        assert!(models_dev.contains("models.dev"));
        assert!(chatgpt.contains("ChatGPT"));
        assert!(models_failed.starts_with(models_dev));
        assert!(!chatgpt_failed.starts_with(models_dev));
        assert!(chatgpt_failed.ends_with(chatgpt));
        assert!(!models_failed.ends_with(chatgpt));
        assert!(skipped_chatgpt.starts_with(models_dev));
        assert!(!skipped_chatgpt.ends_with(chatgpt));
    }

    fn snapshot(with_model: bool) -> ModelCatalogView {
        let model = cookie_agent_protocol::AvailableModelDescriptor {
            key: "custom.test/model".parse().expect("model key"),
            display_name: "Model".to_owned(),
            capabilities: cookie_agent_protocol::ModelCapabilities {
                input: [cookie_agent_protocol::Modality::Text]
                    .into_iter()
                    .collect(),
                output: [cookie_agent_protocol::Modality::Text]
                    .into_iter()
                    .collect(),
                context_tokens: 4096,
                output_tokens: 1024,
                tool_calling: true,
                parallel_tool_calls: true,
                structured_output: false,
                reasoning: false,
                temperature: true,
                top_p: true,
                seed: true,
                native_replay: cookie_agent_protocol::ReplayCapability::Unsupported,
                cancellation: cookie_agent_protocol::CancellationCapability::LocalOnly,
                media: Default::default(),
            },
            input_media: Vec::new(),
            variants: Vec::new(),
            variant_order: Vec::new(),
            default_variant: None,
        };
        let selection = cookie_agent_protocol::ModelSelection {
            model: model.key.clone(),
            variant: None,
        };
        ModelCatalogView {
            default_agent: None,
            revision: cookie_agent_protocol::ViewRevision::new("view-test").expect("view revision"),
            catalog: cookie_agent_protocol::CatalogStatus {
                source: CatalogSource::Network,
                stale: false,
                age: cookie_agent_protocol::CatalogAge::Current,
                provider_quarantine_count: 0,
                model_quarantine_count: 0,
                last_error: None,
            },
            providers: Vec::new(),
            models: if with_model { vec![model] } else { Vec::new() },
            agents: if with_model {
                vec![cookie_agent_protocol::AgentDescriptor {
                    official: false,
                    official_version: None,
                    unavailable: None,
                    id: cookie_agent_protocol::AgentId::new("default").expect("agent ID"),
                    preset: None,
                    description: "Built-in default coding agent".to_owned(),
                    mode: cookie_agent_protocol::AgentMode::Primary,
                    enabled: true,
                    runnable_as_root: true,
                    resolved_fallback: vec![selection],
                    delegation_targets: Vec::new(),
                    runtime: None,
                    runtimes: Vec::new(),
                    unset_models: Vec::new(),
                }]
            } else {
                Vec::new()
            },
        }
    }

    #[test]
    fn empty_guidance_is_exact() {
        assert_eq!(
            EMPTY_RUNTIME_GUIDANCE.as_bytes(),
            b"type /connect to continue"
        );
    }

    #[test]
    fn models_with_synthetic_agent_are_not_empty() {
        let mut state = RuntimeState::default();
        state.install_initial(snapshot(true));
        assert_eq!(state.phase(), RuntimePhase::Ready);
    }

    #[test]
    fn runtime_without_available_models_is_empty() {
        let mut state = RuntimeState::default();
        state.install_initial(snapshot(false));
        assert_eq!(state.phase(), RuntimePhase::Empty);
        assert_eq!(state.durable_explanation(), None);
    }

    #[test]
    fn an_acp_agent_without_models_is_enough_to_go_on() {
        let mut only_acp = snapshot(false);
        only_acp.agents = vec![cookie_agent_protocol::AgentDescriptor {
            official: false,
            official_version: None,
            unavailable: None,
            id: cookie_agent_protocol::AgentId::new("codex").expect("agent ID"),
            preset: None,
            description: "Codex".to_owned(),
            mode: cookie_agent_protocol::AgentMode::All,
            enabled: true,
            runnable_as_root: true,
            resolved_fallback: vec![cookie_agent_protocol::acp_model_selection(
                &cookie_agent_protocol::AgentId::new("codex").expect("agent ID"),
            )],
            delegation_targets: Vec::new(),
            runtime: None,
            runtimes: vec![
                serde_json::from_value(
                    serde_json::json!({"runtime_id": "local", "agent": "codex", "available": true}),
                )
                .expect("runtime"),
            ],
            unset_models: Vec::new(),
        }];
        let mut state = RuntimeState::default();
        state.install_initial(only_acp.clone());
        assert_eq!(state.phase(), RuntimePhase::Ready);
        only_acp.agents[0].enabled = false;
        let mut state = RuntimeState::default();
        state.install_initial(only_acp);
        assert_eq!(state.phase(), RuntimePhase::Empty);
    }

    #[test]
    fn empty_runtime_names_configured_providers_without_usable_models() {
        let mut empty = snapshot(false);
        empty.providers = vec![
            serde_json::from_value(serde_json::json!({
                "id": "kimi-code",
                "display_name": "Kimi Code",
                "presence": "current",
                "support": {"state": "supported", "reason": null},
                "setup_fields": [],
                "auth_methods": [],
                "configuration": "authored",
                "effective_auth_state": "authored_api_key",
                "durable_connection": null,
                "quarantine": null,
                "documentation_url": null,
                "environment": [],
                "model_counts": {"available": 0, "quarantined": 4, "unsupported": 0, "needs_setup": 0, "needs_credentials": 0},
                "unavailable_models": []
            }))
            .expect("provider"),
        ];
        let mut state = RuntimeState::default();
        state.install_initial(empty);
        assert_eq!(state.phase(), RuntimePhase::Empty);
        assert_eq!(
            state.durable_explanation(),
            Some(
                "No usable models from kimi-code (4 unavailable); /connect details list the reasons"
            )
        );
    }
}
