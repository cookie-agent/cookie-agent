//! Session-local model continuation derived from existing durable events.
use std::borrow::Borrow;

use crate::{EventPayload, ModelFinishReason, ModelSelection, RunId, RunSelection, StoredEvent};

/// What a session's next run starts from, as `SessionMeta.settings` reports
/// it (client protocol 6.0.0; `docs/site/specs/session-setup.md` section
/// 4.1).
#[derive(
    Clone, Debug, Default, Eq, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize,
)]
pub struct SessionMetaSettings {
    /// The session's model; absent until something is picked or a run moves
    /// it, when the session runs on its `creation_selection`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionModelSettings>,
    /// The session's tool group and skill choices.
    #[serde(default, skip_serializing_if = "crate::ToolExposure::is_empty")]
    pub tool_exposure: crate::ToolExposure,
    /// The tree's permission mode, on a root only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::PermissionMode>,
}

impl SessionMetaSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A session's `settings.json`: its settings, kept beside its log and
/// changed only when a client changes them, or when a run's model moved
/// (`docs/site/specs/session-setup.md` section 4). Members a newer build
/// added are kept, and written back with the rest.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct SessionSettings {
    pub version: u32,
    /// How many times the file was written.
    pub revision: u64,
    /// The `revision` of the latest write that changed
    /// `permission_overlay`: the epoch a pending approval compares, which
    /// the other settings leave alone.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub overlay_revision: u64,
    /// Absent until something is picked or a run moves it, when the session
    /// runs on its `creation_selection`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionModelSettings>,
    #[serde(default)]
    pub permission_overlay: crate::SessionPermissionOverlay,
    #[serde(default)]
    pub tool_exposure: crate::ToolExposure,
    /// The tree's mode, on a root only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::PermissionMode>,
    /// The tree's grants, on a root only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tree_grants: Vec<crate::TreeApprovalGrant>,
    #[serde(flatten)]
    pub unknown: std::collections::BTreeMap<String, serde_json::Value>,
}

impl SessionSettings {
    /// The version of `settings.json` this build writes.
    pub const VERSION: u32 = 1;
}

/// A session's model setting (client protocol 6.0.0).
#[derive(
    Clone, Debug, Eq, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize,
)]
pub struct SessionModelSettings {
    pub selection: RunSelection,
    /// The model and effort the session was asked to run on, as a cron or
    /// webhook template or `delegate_subagent` wrote them; absent for a
    /// plain pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<crate::JobModel>,
    /// Whether the session settled on a fallback of its selection's chain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled_fallback: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct SessionModelState {
    pub selection: Option<RunSelection>,
    pub successful_fallback: bool,
    run: Option<RunId>,
    chain: Vec<ModelSelection>,
    /// The models the latest run fell back to (`model_fallback`'s `to`): a
    /// run of history format 9 freezes no chain, so a turn committed on
    /// one of them is what settles it on a fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moved: Vec<ModelSelection>,
}

impl SessionModelState {
    /// The model a session's settings hold, as the fallback rule reads it
    /// ([`Self::continuation`]): no run or chain of its own.
    #[must_use]
    pub fn of_settings(model: Option<&SessionModelSettings>) -> Self {
        Self {
            selection: model.map(|model| model.selection.clone()),
            successful_fallback: model.is_some_and(|model| model.settled_fallback),
            ..Self::default()
        }
    }

    pub fn from_events<E: Borrow<StoredEvent>>(events: &[E]) -> Self {
        let mut state = Self::default();
        for event in events {
            let event: &StoredEvent = event.borrow();
            state.apply(event.run_id, &event.payload);
        }
        state
    }

    pub fn apply(&mut self, run: Option<RunId>, event: &EventPayload) {
        match event {
            EventPayload::SessionCreated {
                creation_selection, ..
            } => {
                self.selection = Some(creation_selection.clone());
            }
            // An explicit pick names exactly what the next run starts from,
            // so a fallback the session had settled on no longer applies.
            EventPayload::SessionModelSelected { selection }
                if self.selection.as_ref() != Some(selection) =>
            {
                self.selection = Some(selection.clone());
                self.successful_fallback = false;
                // Only the next run may settle this choice onto a fallback.
                // An already-admitted run still uses its own frozen chain.
                self.run = None;
                self.chain.clear();
                self.moved.clear();
            }
            EventPayload::RunStarted {
                selection, agent, ..
            } => {
                self.successful_fallback &= self.selection.as_ref() == Some(selection);
                self.selection = Some(selection.clone());
                self.chain = agent
                    .iter()
                    .flat_map(|agent| agent.selected_suffix())
                    .map(|binding| binding.selection.clone())
                    .collect();
                self.moved.clear();
                self.run = run;
            }
            EventPayload::ModelFallback { to, .. } if run.is_some() && run == self.run => {
                self.moved.push(to.selection.clone());
            }
            EventPayload::ModelTurnCommitted {
                resolved_model,
                turn,
                ..
            } if run.is_some() && run == self.run && successful_finish(&turn.finish_reason) => {
                // Temporary skill overrides outside the frozen chain do not change
                // the session default. ModelFallback alone is only an attempted move.
                if (self
                    .chain
                    .iter()
                    .position(|model| *model == resolved_model.selection)
                    .is_some_and(|index| index > 0)
                    || self.moved.contains(&resolved_model.selection))
                    && let Some(selection) = &mut self.selection
                {
                    selection.model = resolved_model.selection.clone();
                    self.successful_fallback = true;
                }
            }
            _ => {}
        }
    }

    /// The fallback chain the session's latest run was frozen with, from the
    /// model it started on. Empty before the first run, and after an explicit
    /// pick until the next run freezes one.
    #[must_use]
    pub fn chain(&self) -> &[ModelSelection] {
        &self.chain
    }

    /// Resolve a stale/default selection against a freshly frozen chain. Exact
    /// model+variant identities, not an index from an earlier configuration, match.
    pub fn continuation(
        &self,
        requested: &RunSelection,
        chain: &[ModelSelection],
        reset: bool,
    ) -> RunSelection {
        if !reset
            && self.successful_fallback
            && let Some(selected) = &self.selection
            && selected.agent == requested.agent
            && selected.preset == requested.preset
            && let Some(requested_index) = chain.iter().position(|model| *model == requested.model)
            && let Some(selected_index) = chain.iter().position(|model| *model == selected.model)
            && requested_index < selected_index
        {
            return selected.clone();
        }
        requested.clone()
    }
}

/// The models a run falls back along: `model` first, then the other models
/// of `list`, its agent's, in their order, whether they come before or after
/// it (`docs/site/specs/session-setup.md` decision 4).
pub fn model_first(
    model: &ModelSelection,
    list: impl IntoIterator<Item = ModelSelection>,
) -> Vec<ModelSelection> {
    std::iter::once(model.clone())
        .chain(
            list.into_iter()
                .filter(|candidate| candidate.model != model.model),
        )
        .collect()
}

fn successful_finish(reason: &ModelFinishReason) -> bool {
    match reason {
        // A tool-calling or output-limited turn still establishes a working model.
        ModelFinishReason::Stop | ModelFinishReason::ToolCalls | ModelFinishReason::Length => true,
        ModelFinishReason::ContentFilter | ModelFinishReason::Cancelled | ModelFinishReason::Error
        | ModelFinishReason::Aborted | ModelFinishReason::Timeout | ModelFinishReason::Refused
        // Unknown and vendor-specific reasons are not positive success evidence.
        | ModelFinishReason::Unknown | ModelFinishReason::Other(_) => false,
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(model: &str) -> RunSelection {
        RunSelection {
            agent: "primary".parse().unwrap(),
            preset: None,
            model: ModelSelection {
                model: format!("test/{model}").parse().unwrap(),
                variant: None,
            },
            acp_runtime: None,
        }
    }

    fn committed(model: &RunSelection, finish_reason: ModelFinishReason) -> EventPayload {
        EventPayload::ModelTurnCommitted {
            attempt_id: crate::AttemptId::new_v7(),
            model_turn_seq: 2,
            input_through_seq: 1,
            resolved_model: crate::ResolvedModelRef {
                selection: model.model.clone(),
                provider_id: "test".parse().unwrap(),
                model_id: model.model.model.model_id().clone(),
                adapter_id: crate::AdaptorId::OPENAI_COMPATIBLE,
                selection_fingerprint: crate::Sha256Digest::of_bytes(b"fixture"),
            },
            turn: crate::PersistedModelTurn {
                content: vec![],
                provider_options: Default::default(),
                finish_reason,
                usage: Default::default(),
                response_metadata: Default::default(),
                provider_metadata: Default::default(),
                native_replay: None,
            },
            warnings: vec![],
            prefix_fingerprint: None,
        }
    }

    /// A run of history format 9 records no fallback chain: it settles on
    /// a model it moved to by a `model_fallback`, and only on such a model.
    #[test]
    fn a_lean_run_settles_on_a_model_it_fell_back_to() {
        let a = selection("a");
        let b = selection("b");
        let c = selection("c");
        let run = Some(RunId::new_v7());
        let resolved = |model: &RunSelection| match committed(model, ModelFinishReason::Stop) {
            EventPayload::ModelTurnCommitted { resolved_model, .. } => resolved_model,
            _ => unreachable!("a committed turn"),
        };
        let mut state = SessionModelState::default();
        state.apply(
            run,
            &EventPayload::RunStarted {
                client_run_id: crate::ClientRunId::new("lean").unwrap(),
                selection: a.clone(),
                agent: None,
                revisions: None,
                internal_agents: Vec::new(),
                input_through_seq: 1,
            },
        );
        let mut unmoved = state.clone();
        unmoved.apply(run, &committed(&c, ModelFinishReason::Stop));
        assert_eq!(unmoved.selection, Some(a.clone()));
        assert!(!unmoved.successful_fallback);

        state.apply(
            run,
            &EventPayload::ModelFallback {
                from: resolved(&a),
                to: resolved(&b),
                from_fallback_index: 0,
                to_fallback_index: 1,
                attempts_on_from: 1,
                error: crate::ModelErrorSummary {
                    response_body: None,
                    kind: crate::ModelErrorKind::RateLimited,
                    message: crate::SafeErrorMessage::new("rate limited").unwrap(),
                    retryable: true,
                    stage: crate::ModelErrorStage::ResponseHeaders,
                    http_status: Some(429),
                    bytes_received: 0,
                    vendor_code: None,
                    request_id: None,
                    retry_after_ms: None,
                },
            },
        );
        state.apply(run, &committed(&b, ModelFinishReason::Stop));
        assert_eq!(state.selection, Some(b.clone()));
        assert!(state.successful_fallback);
    }

    #[test]
    fn only_successful_finish_reasons_advance_fallback_and_later_failure_keeps_progress() {
        let a = selection("a");
        let b = selection("b");
        let c = selection("c");
        let run = Some(RunId::new_v7());
        let initial = SessionModelState {
            selection: Some(a.clone()),
            run,
            chain: vec![a.model.clone(), b.model.clone(), c.model.clone()],
            successful_fallback: false,
            moved: Vec::new(),
        };
        for (reason, success) in [
            (ModelFinishReason::Stop, true),
            (ModelFinishReason::ToolCalls, true),
            (ModelFinishReason::Length, true),
            (ModelFinishReason::Cancelled, false),
            (ModelFinishReason::Aborted, false),
            (ModelFinishReason::Error, false),
            (ModelFinishReason::Timeout, false),
            (ModelFinishReason::ContentFilter, false),
            (ModelFinishReason::Refused, false),
            (ModelFinishReason::Unknown, false),
            (ModelFinishReason::Other("vendor-specific".into()), false),
        ] {
            let mut state = initial.clone();
            state.apply(run, &committed(&b, reason.clone()));
            assert_eq!(
                state.selection,
                Some(if success { b.clone() } else { a.clone() }),
                "{reason:?}"
            );
            assert_eq!(state.successful_fallback, success, "{reason:?}");
            if !success {
                state.apply(run, &committed(&b, ModelFinishReason::ToolCalls));
                state.apply(run, &committed(&c, reason));
                state.apply(
                    run,
                    &EventPayload::run_finished(crate::RunOutcome::Failed {
                        error: crate::SafeErrorMessage::new("later run failure").unwrap(),
                        model_error: None,
                        resolved_model: None,
                    }),
                );
                state.apply(
                    run,
                    &EventPayload::run_finished(crate::RunOutcome::Cancelled { reason: None }),
                );
                assert_eq!(state.selection, Some(b.clone()));
                assert!(state.successful_fallback);
                assert_eq!(state.continuation(&a, &initial.chain, false), b);
            }
        }
    }

    #[test]
    fn an_explicit_pick_becomes_the_selection_and_drops_a_settled_fallback() {
        let a = selection("a");
        let b = selection("b");
        let run = Some(RunId::new_v7());
        let mut state = SessionModelState {
            selection: Some(b.clone()),
            run,
            chain: vec![a.model.clone(), b.model.clone()],
            successful_fallback: true,
            moved: Vec::new(),
        };
        // Re-picking the current selection changes nothing.
        state.apply(
            None,
            &EventPayload::SessionModelSelected {
                selection: b.clone(),
            },
        );
        assert!(state.successful_fallback);
        // Picking the primary again means start there, not at the fallback.
        state.apply(
            None,
            &EventPayload::SessionModelSelected {
                selection: a.clone(),
            },
        );
        assert_eq!(state.selection, Some(a.clone()));
        assert!(!state.successful_fallback);
        assert_eq!(
            state.continuation(&a, &[a.model.clone(), b.model.clone()], false),
            a
        );
    }

    #[test]
    fn a_pending_pick_is_not_replaced_by_the_active_runs_fallback() {
        let a = selection("a");
        let b = selection("b");
        let c = selection("c");
        let run = Some(RunId::new_v7());
        let mut state = SessionModelState {
            selection: Some(a.clone()),
            run,
            chain: vec![a.model.clone(), b.model.clone(), c.model.clone()],
            successful_fallback: false,
            moved: Vec::new(),
        };
        state.apply(
            None,
            &EventPayload::SessionModelSelected {
                selection: a.clone(),
            },
        );
        state.apply(run, &committed(&b, ModelFinishReason::ToolCalls));
        assert_eq!(state.selection, Some(b));
        assert!(
            state.successful_fallback,
            "a same-selection pick is a no-op"
        );

        state.apply(
            None,
            &EventPayload::SessionModelSelected {
                selection: a.clone(),
            },
        );
        state.apply(run, &committed(&c, ModelFinishReason::Stop));
        assert_eq!(state.selection, Some(a));
        assert!(!state.successful_fallback);
    }

    #[test]
    fn continuation_uses_exact_identity_and_respects_scope_and_reset() {
        let a = selection("a");
        let b = selection("b");
        let c = selection("c");
        let state = SessionModelState {
            selection: Some(b.clone()),
            successful_fallback: true,
            ..Default::default()
        };
        let chain = vec![a.model.clone(), b.model.clone(), c.model.clone()];
        assert_eq!(state.continuation(&a, &chain, false), b);
        assert_eq!(state.continuation(&a, &chain, true), a);
        assert_eq!(state.continuation(&c, &chain, false), c);
        assert_eq!(
            state.continuation(
                &a,
                &[a.model.clone(), c.model.clone(), b.model.clone()],
                false
            ),
            b
        );
        assert_eq!(
            state.continuation(&a, &[a.model.clone(), c.model], false),
            a
        );
        let mut other = a.clone();
        other.agent = "other".parse().unwrap();
        assert_eq!(state.continuation(&other, &chain, false), other);
        other = a.clone();
        other.preset = Some("python".into());
        assert_eq!(state.continuation(&other, &chain, false), other);
        let mut variant_b = b;
        variant_b.model.variant = Some("fast".parse().unwrap());
        let state = SessionModelState {
            selection: Some(variant_b.clone()),
            successful_fallback: true,
            ..Default::default()
        };
        assert_eq!(state.continuation(&a, &chain, false), a);
        assert_eq!(
            state.continuation(&a, &[a.model.clone(), variant_b.model.clone()], false),
            variant_b
        );
    }

    #[test]
    fn reset_flag_is_optional_and_round_trips_without_changing_events() {
        let wire = serde_json::json!({"session":crate::SessionId::new_v7(),"client_run_id":"test","selection":selection("a"),"content":[{"type":"text","text":"hello"}]});
        let mut params: crate::RunStartParams = serde_json::from_value(wire.clone()).unwrap();
        assert!(!params.reset_fallback);
        assert_eq!(serde_json::to_value(&params).unwrap(), wire);
        params.reset_fallback = true;
        assert_eq!(
            serde_json::to_value(params).unwrap()["reset_fallback"],
            true
        );
    }

    #[test]
    fn the_runs_model_goes_first_and_the_list_follows_in_its_order() {
        let list = || ["a", "b", "c"].map(|model| selection(model).model);
        let first = |model: &str| {
            model_first(&selection(model).model, list())
                .into_iter()
                .map(|selection| selection.model.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(first("a"), ["test/a", "test/b", "test/c"]);
        assert_eq!(first("b"), ["test/b", "test/a", "test/c"]);
        assert_eq!(first("c"), ["test/c", "test/a", "test/b"]);
        assert_eq!(first("z"), ["test/z", "test/a", "test/b", "test/c"]);
    }
}
