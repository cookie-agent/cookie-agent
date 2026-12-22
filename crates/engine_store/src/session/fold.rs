//! Event-log folds that build session projections and summaries.

use super::*;

#[cfg(test)]
pub(super) fn projection_fold_count() -> u64 {
    PROJECTION_FOLDS.with(std::cell::Cell::get)
}

/// Test-only: skips the per-append reference fold for the rest of the
/// process, so a timing test measures the append path rather than the
/// differential check, whichever thread appends.
#[cfg(any(test, feature = "test-support"))]
pub fn skip_reference_fold() {
    SKIP_REFERENCE_FOLD.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reference_fold_skipped() -> bool {
    SKIP_REFERENCE_FOLD.load(std::sync::atomic::Ordering::Relaxed)
}

/// Asserts that two projections of the same log are field-identical. The log
/// itself is compared by identity/tip rather than by folding the events.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn assert_projection_equivalent(
    actual: &SessionProjection,
    expected: &SessionProjection,
) {
    assert_eq!(actual.meta, expected.meta, "meta");
    assert_eq!(
        actual.creation_agent, expected.creation_agent,
        "creation_agent"
    );
    assert_eq!(actual.status, expected.status, "status");
    assert_eq!(actual.usage, expected.usage, "usage");
    assert_eq!(actual.usage_rollup, expected.usage_rollup, "usage_rollup");
    assert_eq!(actual.runs, expected.runs, "runs");
    assert_eq!(
        actual.rename_records, expected.rename_records,
        "rename_records"
    );
    assert_eq!(
        actual.permission_overlay, expected.permission_overlay,
        "permission_overlay"
    );
    assert_eq!(
        actual.tool_exposure, expected.tool_exposure,
        "tool_exposure"
    );
    assert_eq!(
        actual.permission_mode, expected.permission_mode,
        "permission_mode"
    );
    assert_eq!(
        actual.runtime_attachments, expected.runtime_attachments,
        "runtime_attachments"
    );
    assert_eq!(
        actual.automatic_title_eligible, expected.automatic_title_eligible,
        "automatic_title_eligible"
    );
    let logs_match = Arc::ptr_eq(&actual.log, &expected.log)
        || (actual.log.physical_tip_seq() == expected.log.physical_tip_seq()
            && actual.log.event_snapshot().len() == expected.log.event_snapshot().len());
    assert!(logs_match, "log tip/length");
}

/// Whether an automatic title may still be generated, folded from the
/// visible `SessionTitleCommitted` records in log order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(super) struct AutomaticTitleEligibility {
    latest_automatic: Option<u64>,
    /// Latest user or delegated change, and whether it was a reset.
    latest_user: Option<(u64, bool)>,
}

impl AutomaticTitleEligibility {
    pub(super) fn observe(&mut self, seq: u64, change: &SessionTitleChange) {
        match change {
            SessionTitleChange::InternalAgentSet { .. }
            | SessionTitleChange::FallbackSet { .. } => {
                self.latest_automatic = Some(seq);
            }
            SessionTitleChange::DelegatedSet { .. }
            | SessionTitleChange::UserSet { .. }
            | SessionTitleChange::UserClear { .. } => self.latest_user = Some((seq, false)),
            SessionTitleChange::UserReset { .. } => self.latest_user = Some((seq, true)),
        }
    }

    #[must_use]
    pub(super) fn eligible(self) -> bool {
        match self.latest_user {
            Some((_, false)) => false,
            Some((reset_seq, true)) => self.latest_automatic.is_none_or(|seq| seq < reset_seq),
            None => self.latest_automatic.is_none(),
        }
    }
}

/// When `events` last saw activity: its tip, or, when the tip is quiet
/// ([`super::QUIET_ORIGIN`], or the store raising the log's history format),
/// the latest event before that is not.
fn quiet(event: &StoredEvent) -> bool {
    matches!(event.payload, EventPayload::HistoryFormatRaised { .. })
        || event
            .origin
            .as_ref()
            .is_some_and(|origin| origin.as_str() == super::QUIET_ORIGIN)
}

pub fn projection(log: Arc<EventLog>) -> Result<SessionProjection, SessionError> {
    refold(log, None)
}

/// Folds `log` again, sharing the agent snapshots `previous` already holds
/// for the same log. A `RunStarted` record is immutable and unique per run,
/// so its snapshot never changes between folds.
pub(super) fn refold(
    log: Arc<EventLog>,
    previous: Option<&SessionProjection>,
) -> Result<SessionProjection, SessionError> {
    #[cfg(any(test, feature = "test-support"))]
    PROJECTION_FOLDS.with(|count| count.set(count.get() + 1));
    let previous = previous.filter(|previous| Arc::ptr_eq(&previous.log, &log));
    // A log that opened without reading itself whole folded this as it read.
    if previous.is_none()
        && let Some(folds) = log.opened_folds()
    {
        return SessionProjection::new(folds, log);
    }
    let folded = projection_fold_with(Arc::clone(&log), previous)?;
    // A log that read its whole file for this fold lets go here of what its
    // window does not hold.
    log.narrow_window();
    Ok(folded)
}

/// Test-only: panics unless `folds`, what `log` folded as it opened, are what
/// `parsed`, the same file read whole, folds to.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn assert_opened_folds_as_parsed(
    log: &Arc<EventLog>,
    folds: ProjectionFolds,
    parsed: &Arc<EventLog>,
) {
    let whole = projection_fold(Arc::clone(parsed)).expect("reference fold");
    let opened = SessionProjection::new(folds, Arc::clone(log)).expect("settings");
    assert_projection_equivalent(&opened, &whole);
    assert_eq!(
        serde_json::to_vec(&opened.folds).expect("folds serialize"),
        serde_json::to_vec(&whole.folds).expect("folds serialize"),
        "what a log opened without reading it whole folds to differs from a parse's"
    );
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn projection_fold(log: Arc<EventLog>) -> Result<SessionProjection, SessionError> {
    projection_fold_with(log, None)
}

fn projection_fold_with(
    log: Arc<EventLog>,
    previous: Option<&SessionProjection>,
) -> Result<SessionProjection, SessionError> {
    let physical_tip = log.last_event().expect("creation checked by EventLog");
    let creation = log.creation().expect("creation checked by EventLog");
    // A full fold sees every usage record up front, so a turn whose usage is
    // recorded later never counts at its commit. This pass also finds the last
    // record that counts as activity.
    let mut recorded_usage_turns = HashSet::new();
    let mut last_activity = physical_tip.timestamp;
    for event in log.history()? {
        let event = event?;
        if let EventPayload::ModelUsageRecorded { model_turn_seq, .. } = event.payload {
            recorded_usage_turns.insert(model_turn_seq);
        }
        if !quiet(&event) {
            last_activity = event.timestamp;
        }
    }
    let mut folds = ProjectionFolds::of_creation(
        &creation,
        previous.map(|previous| previous.creation_agent.clone()),
    )
    .expect("creation checked by EventLog");
    folds.meta.last_activity = last_activity;
    folds.finish_read(log.physical_tip_seq(), log.diagnostics());
    let mut projection = SessionProjection {
        folds,
        log: log.clone(),
        settings: Arc::default(),
    };
    let step = FoldStep::Full {
        recorded_usage_turns: &recorded_usage_turns,
        previous,
    };
    for envelope in log.history()? {
        let observed = projection.observe(&*envelope?, step);
        debug_assert!(
            matches!(observed, Observed::Applied { .. }),
            "a full fold applies every event"
        );
    }
    // A refold keeps the settings the session has; they need not be in its
    // file yet.
    projection.settings = match previous {
        Some(previous) => Arc::clone(&previous.settings),
        None => Arc::new(super::load_settings(&projection.folds, &log)?),
    };
    projection.apply_settings();
    Ok(projection)
}

/// How [`SessionProjection::observe`] is being driven.
#[derive(Clone, Copy)]
pub(super) enum FoldStep<'a> {
    /// Folding a whole visible log from its creation record.
    Full {
        /// `model_turn_seq`s that have a `ModelUsageRecorded` anywhere in the
        /// log.
        recorded_usage_turns: &'a HashSet<u64>,
        /// An earlier fold of the same log whose agent snapshots are reused.
        previous: Option<&'a SessionProjection>,
    },
    /// Applying one event just appended to a log the projection already
    /// folds.
    Append,
}

/// What [`SessionProjection::observe`] did with one appended event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Observed {
    /// The event was applied. `durable_meta` reports whether it changed the
    /// metadata beyond its tip, such as title, status, or when a message last
    /// arrived, which other processes read from the `metadata` cache.
    Applied { durable_meta: bool },
    /// The event cannot be applied in place; the log needs a full fold.
    NeedsRefold,
}

/// How many runs that ended a windowed log's projection keeps, and what may still
/// name them: a retry of a run's `client_run_id`, and records that follow a run's
/// end by a moment, as a title's internal agent does.
pub(crate) const ENDED_RUNS_KEPT: usize = 16;

/// How many of the latest committed turns' tool names a projection keeps, for
/// the calls that start from them.
const TOOL_NAME_TURNS: u64 = 16;

/// Fold state a projection keeps beyond its public fields, so an appended
/// event can be applied in place instead of refolding the log.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct ProjectionFoldState {
    user_title: Option<Option<SessionTitle>>,
    delegated_title: Option<SessionTitle>,
    automatic_title: Option<SessionTitle>,
    title_eligibility: AutomaticTitleEligibility,
    /// Tool name of each committed tool-call part of the last
    /// [`TOOL_NAME_TURNS`] turns, by `(model_turn_seq, content_index)`. A later
    /// committed turn with the same sequence replaces the names it carries.
    #[serde(with = "crate::events::sorted::map")]
    tool_names: HashMap<(u64, u32), String>,
    /// Committed turns whose usage counted at their commit because no
    /// `ModelUsageRecorded` for them was known, by `model_turn_seq`.
    #[serde(with = "crate::events::sorted::map")]
    provisional_usage: HashMap<u64, ProvisionalUsage>,
    /// The session's goal, which `meta.waiting_on` reports while active.
    goals: crate::goal_projection::GoalFold,
    /// Whether what settled can go (`docs/site/specs/forever-sessions.md`
    /// section 6): the log's window is an ACP agent's, or a native model's
    /// checkpoint started its context.
    letting_go: crate::events::LettingGo,
    /// Some run left [`ProjectionFolds::runs`]: [`SessionProjection::run_outcome`]
    /// reads the log for one not there.
    runs_let_go: bool,
    /// Queued sends were already counted at admission. Keep just their
    /// identities, not their content, to recognize a run that drains one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    queued_sends: BTreeMap<u64, ClientRunId>,
    /// The delegations no record finished yet, by their parent run: a tree load
    /// asks of such a run how it ended.
    #[serde(with = "crate::events::sorted::map")]
    open_delegations: HashMap<cookie_agent_protocol::InvocationId, RunId>,
    /// The record of the system prompt in force: the latest
    /// `system_prompt_composed`, or a later `run_started` (or, before any
    /// run, `session_created`) that carries its agent's
    /// (`docs/site/specs/session-setup.md` section 5.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_seq: Option<u64>,
}

impl ProjectionFoldState {
    /// The record of the system prompt in force, when one is.
    #[must_use]
    pub fn prompt_seq(&self) -> Option<u64> {
        self.prompt_seq
    }

    /// Whether the user or a delegation named the session: an automatic
    /// title no longer shows.
    pub fn titled_by_user(&self) -> bool {
        self.user_title.is_some() || self.delegated_title.is_some()
    }
}

/// Where a committed turn's provisionally counted usage sits in the rollup.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct ProvisionalUsage {
    model: cookie_agent_protocol::ModelKey,
    /// Index of the turn's observation in its model rollup.
    observation: usize,
}

impl ProjectionFolds {
    /// What a log holding only `creation` folds to; `None` when that is no
    /// session's creation. `creation_agent` shares an earlier fold's snapshot.
    pub(crate) fn of_creation(
        creation: &StoredEvent,
        creation_agent: Option<Arc<AgentSnapshot>>,
    ) -> Option<Self> {
        let EventPayload::SessionCreated {
            history_format: _,
            origin,
            short_id,
            cwd_identity,
            creation_selection,
            creation_agent: created_with,
            delegation_ceiling: _,
            inherited_models: _,
            revisions,
            cron,
            webhook,
        } = &creation.payload
        else {
            return None;
        };
        Some(Self {
            meta: SessionMeta {
                settings: Default::default(),
                cache_compaction: None,
                archived_at: None,
                needs_you: Vec::new(),
                subagents: 0,
                running_subagents: 0,
                queue: Vec::new(),
                session_id: creation.session_id,
                origin: origin.clone(),
                short_id: Some(short_id.clone()),
                cwd_identity: cwd_identity.clone(),
                creation_selection: creation_selection.clone(),
                runtime_revision: revisions.runtime_revision.clone(),
                catalog_revision: revisions.catalog_revision.clone(),
                provider_state_revision: revisions.provider_state_revision.clone(),
                model_revision: revisions.model_revision.clone(),
                agent_revision: revisions.agent_revision.clone(),
                recipe_registry_revision: revisions.recipe_registry_revision.clone(),
                manifest_revision: revisions.manifest_revision.clone(),
                title: None,
                title_updated_seq: 0,
                last_event_seq: creation.seq,
                last_activity: creation.timestamp,
                last_agent_activity: None,
                last_incoming_message: None,
                status: SessionStatus::Idle,
                skipped_events: Vec::new(),
                attachments: Vec::new(),
                project: None,
                waiting_on: Vec::new(),
                delegated_attachments: Vec::new(),
                cron: cron.clone(),
                webhook: webhook.clone(),
                held: None,
                unread: false,
                pinned: false,
            },
            // History format 8 and older records the creation agent.
            creation_agent: match creation_agent {
                Some(creation_agent) => creation_agent,
                None => Arc::new(created_with.as_deref()?.clone()),
            },
            status: SessionStatus::Idle,
            usage: None,
            usage_rollup: UsageRollup::default(),
            runs: HashMap::new(),
            rename_records: HashMap::new(),
            permission_overlay: SessionPermissionOverlay::default(),
            tool_exposure: cookie_agent_protocol::ToolExposure::default(),
            permission_mode: None,
            runtime_attachments: cookie_agent_protocol::RuntimeAttachmentFold::default(),
            automatic_title_eligible: AutomaticTitleEligibility::default().eligible(),
            fold: ProjectionFoldState {
                prompt_seq: created_with.is_some().then_some(creation.seq),
                ..ProjectionFoldState::default()
            },
        })
    }

    /// Folds the next record of a log being read as a live append folds it.
    /// `false` when it needs a full fold of the log, which leaves this unusable.
    pub(crate) fn observe_read(&mut self, event: &StoredEvent) -> bool {
        if matches!(self.observe(event, FoldStep::Append), Observed::NeedsRefold) {
            return false;
        }
        self.meta.last_event_seq = event.seq;
        if !quiet(event) {
            self.meta.last_activity = event.timestamp;
        }
        true
    }

    /// What a read of a whole log says beyond its records: where it ends, and the
    /// lines it could not read.
    pub(crate) fn finish_read(
        &mut self,
        tip: u64,
        diagnostics: &[crate::events::EventLoadDiagnostic],
    ) {
        self.meta.last_event_seq = tip;
        self.meta.skipped_events = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.skipped)
            .map(|diagnostic| cookie_agent_protocol::SkippedEvent {
                seq: diagnostic.seq,
                reason: diagnostic.reason.clone(),
            })
            .collect();
    }

    /// Records arrivals, not delivery to a model. In particular, a run
    /// starting directly is an arrival, but draining a queue is not, and
    /// `UserInputSubmitted` also re-emits inputs carried across a restart.
    fn observe_incoming_message(&mut self, event: &StoredEvent) -> bool {
        use cookie_agent_protocol::{
            AGENT_MESSAGE_DESCRIPTION_PREFIX, AcpMessageDirection, LEGACY_ACP_TASK_DESCRIPTION,
            ProducerOwner,
        };
        let origin = event.origin.as_ref().map(|origin| origin.as_str());
        let from_user =
            origin.is_none_or(|origin| origin == "user" || origin.starts_with("client:"));
        let parent = match &self.meta.origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => Some(*parent_session_id),
            SessionOrigin::Root => None,
        };
        let delegated_input = parent.is_some() && origin == Some("engine:delegation");
        let incoming = match &event.payload {
            EventPayload::RunStarted { client_run_id, .. } => {
                let queued = self.fold.queued_sends.len();
                self.fold.queued_sends.retain(|_, key| key != client_run_id);
                self.fold.queued_sends.len() == queued
                    && !client_run_id.as_str().starts_with("compact:")
                    && (from_user || delegated_input)
            }
            EventPayload::UserInputQueued { client_run_id, .. } => {
                self.fold
                    .queued_sends
                    .insert(event.seq, client_run_id.clone());
                from_user
            }
            EventPayload::UserInputQueueRecalled { queued_seq } => {
                self.fold.queued_sends.remove(queued_seq);
                false
            }
            EventPayload::RunFinished { outcome }
                if outcome.status() != SessionStatus::Completed =>
            {
                // Failure voids the queue. After a restart the next run
                // takes it instead as carried `UserInputSubmitted` records.
                self.fold.queued_sends.clear();
                false
            }
            EventPayload::UserInputQueueVoided {} => {
                self.fold.queued_sends.clear();
                false
            }
            EventPayload::UserInputAdmitted { .. } => from_user || delegated_input,
            EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::Agent { session_id },
                ..
            } => parent == Some(*session_id),
            EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::AcpAgent { .. },
                description,
                ..
            } => {
                parent.is_some()
                    && (description.as_str() == LEGACY_ACP_TASK_DESCRIPTION
                        || description
                            .as_str()
                            .strip_prefix(AGENT_MESSAGE_DESCRIPTION_PREFIX)
                            .is_some_and(|source| source.starts_with("parent agent ")))
            }
            EventPayload::AcpSessionUpdated { update } => {
                parent.is_some()
                    && update.session_message.as_ref().is_some_and(|message| {
                        message.direction == AcpMessageDirection::Received
                            && message.peer.as_deref().is_some_and(|peer| {
                                peer == "parent" || peer.starts_with("parent agent ")
                            })
                    })
            }
            _ => false,
        };
        if incoming && self.meta.last_incoming_message != Some(event.timestamp) {
            self.meta.last_incoming_message = Some(event.timestamp);
            true
        } else {
            false
        }
    }

    /// Folds one visible event into the projection. The metadata tip is the
    /// caller's: a full fold takes it from the log, an append from the event.
    ///
    /// Each step matches what a full fold of the extended log produces. The
    /// one place the two differ is a turn's usage: a full fold knows whether
    /// a `ModelUsageRecorded` for the turn follows, an append does not, so an
    /// append counts the turn at its commit and takes it back out when the
    /// usage record arrives. When that cannot be undone exactly (another
    /// observation for the model followed, or the rollup overflowed), the
    /// step reports [`Observed::NeedsRefold`] before changing anything, so
    /// readers never see a half-applied projection.
    pub(super) fn observe(&mut self, envelope: &StoredEvent, step: FoldStep<'_>) -> Observed {
        let status_before = self.status;
        let mut durable_meta = self.observe_incoming_message(envelope);
        if let Some(overlay) = envelope.payload.session_permission_overlay() {
            self.permission_overlay = overlay.clone();
        }
        match &envelope.payload {
            EventPayload::SessionPermissionSuggestionsSet { suggestions } => {
                self.permission_overlay.suggestions = suggestions.clone();
            }
            EventPayload::SessionToolExposureSet { exposure } => {
                self.tool_exposure = exposure.clone();
            }
            EventPayload::PermissionModeSet { mode } => {
                self.permission_mode = Some(*mode);
            }
            // The prompt in force, whether or not a run wrote it.
            EventPayload::SystemPromptComposed { .. } => {
                self.fold.prompt_seq = Some(envelope.seq);
            }
            EventPayload::SessionProjectSet { project } => {
                self.meta.project = project.clone();
                durable_meta = true;
            }
            EventPayload::AutomaticRunsHeld { reason } => {
                self.meta.held = Some(reason.clone());
                durable_meta = true;
            }
            EventPayload::AutomaticRunsResumed {} => {
                if self.meta.held.take().is_some() {
                    durable_meta = true;
                }
            }
            EventPayload::DelegatedAttachmentsAdded { attachments, .. } => {
                for attachment in attachments {
                    if !self
                        .meta
                        .delegated_attachments
                        .iter()
                        .any(|known| same_place(known, attachment))
                    {
                        self.meta.delegated_attachments.push(attachment.clone());
                    }
                }
                durable_meta = true;
            }
            EventPayload::RuntimeAttached { .. } | EventPayload::RuntimeDetached { .. } => {
                self.runtime_attachments.observe(&envelope.payload);
                self.meta.attachments = self.runtime_attachments.attachments().to_vec();
                durable_meta = true;
            }
            EventPayload::SessionTitleCommitted { change, .. } => {
                let fold = &mut self.fold;
                fold.title_eligibility.observe(envelope.seq, change);
                match change {
                    SessionTitleChange::UserSet { title, .. } => {
                        fold.user_title = Some(Some(title.clone()));
                    }
                    SessionTitleChange::UserClear { .. } => fold.user_title = Some(None),
                    SessionTitleChange::UserReset { .. } => fold.user_title = None,
                    SessionTitleChange::DelegatedSet { title, .. } => {
                        fold.delegated_title = Some(title.clone());
                    }
                    SessionTitleChange::InternalAgentSet { title, .. }
                    | SessionTitleChange::FallbackSet { title } => {
                        fold.automatic_title = Some(title.clone());
                    }
                }
                self.meta.title = fold.user_title.clone().unwrap_or_else(|| {
                    fold.delegated_title
                        .clone()
                        .or_else(|| fold.automatic_title.clone())
                });
                self.meta.title_updated_seq = envelope.seq;
                self.automatic_title_eligible = fold.title_eligibility.eligible();
                if let Some(record) = change.user_rename_record() {
                    self.rename_records
                        .insert(record.client_rename_id.clone(), record);
                }
                durable_meta = true;
            }
            EventPayload::GoalActivated { .. }
            | EventPayload::GoalChecklistRevised { .. }
            | EventPayload::GoalLifecycleChanged { .. } => {
                let was_active = self.fold.goals.is_active();
                // An invalid goal event changes nothing, as the producer
                // projection rejects it.
                let _ = self.fold.goals.observe(envelope);
                let active = self.fold.goals.is_active();
                if active != was_active {
                    // The fold's only kind: the store adds the live ones
                    // where metadata leaves the engine.
                    self.meta.waiting_on = if active {
                        vec![WaitingOn::Goal]
                    } else {
                        Vec::new()
                    };
                    durable_meta = true;
                }
            }
            EventPayload::DelegateChildTerminated {
                status: terminal, ..
            } => {
                self.status = *terminal;
            }
            // An admission (a steer, or input queued for later) may have no
            // run.
            EventPayload::UserInputAdmitted { .. } | EventPayload::UserInputSubmitted { .. } => {
                self.meta.last_agent_activity = Some(envelope.timestamp);
                // The user's submitted input clears a hold.
                if matches!(envelope.payload, EventPayload::UserInputSubmitted { .. })
                    && self.meta.held.take().is_some()
                {
                    durable_meta = true;
                }
            }
            EventPayload::ModelTurnCommitted {
                model_turn_seq,
                turn,
                ..
            } => {
                for (index, part) in turn.content.iter().enumerate() {
                    if let cookie_agent_protocol::PersistedAssistantPart::ToolCall {
                        name, ..
                    } = part
                    {
                        self.fold
                            .tool_names
                            .insert((*model_turn_seq, index as u32), name.as_str().to_owned());
                    }
                }
                // A call starts right after its turn commits, in every log of the
                // store: the names of the last turns are all a start reads.
                self.fold
                    .tool_names
                    .retain(|(turn, _), _| turn + TOOL_NAME_TURNS > *model_turn_seq);
            }
            EventPayload::DelegationReserved { reservation, .. } => {
                self.fold
                    .open_delegations
                    .insert(reservation.invocation_id, reservation.parent_run_id);
            }
            EventPayload::DelegationFinished { invocation_id, .. } => {
                self.fold.open_delegations.remove(invocation_id);
            }
            _ => {}
        }
        if let Some(run_id) = envelope.run_id
            && !self.observe_run_event(run_id, envelope, step)
        {
            return Observed::NeedsRefold;
        }
        self.fold.letting_go.observe(envelope);
        if matches!(
            envelope.payload,
            EventPayload::RunFinished { .. }
                | EventPayload::ToolCallTerminated { .. }
                | EventPayload::DelegationFinished { .. }
                | EventPayload::ModelTurnCommitted { .. }
        ) {
            self.let_go_settled_runs();
        }
        self.meta.status = self.status;
        Observed::Applied {
            durable_meta: durable_meta || self.status != status_before,
        }
    }

    /// Lets go of the runs nothing can still ask about here, while the log's window
    /// is an ACP agent's: those that ended, with no call pending and no delegation
    /// open, but for the latest [`ENDED_RUNS_KEPT`]. What is read of them as an
    /// answer, a run's status and final text, [`SessionProjection::run_outcome`]
    /// reads from the log (`docs/site/specs/forever-sessions.md` section 12).
    fn let_go_settled_runs(&mut self) {
        if !self.fold.letting_go.lets_go() || self.runs.len() <= ENDED_RUNS_KEPT {
            return;
        }
        let open = &self.fold.open_delegations;
        let mut settled = self
            .runs
            .values()
            .filter(|run| run.pending_calls.is_empty() && !open.values().any(|id| *id == run.id))
            .filter_map(|run| Some((run.ended_seq?, run.id)))
            .collect::<Vec<_>>();
        if settled.len() <= ENDED_RUNS_KEPT {
            return;
        }
        settled.sort_unstable_by_key(|(seq, _)| *seq);
        for (_, run) in &settled[..settled.len() - ENDED_RUNS_KEPT] {
            self.runs.remove(run);
        }
        self.fold.runs_let_go = true;
    }

    /// The run-owned part of [`Self::observe`]. `false` when the step needs a
    /// full fold.
    fn observe_run_event(
        &mut self,
        run_id: RunId,
        envelope: &StoredEvent,
        step: FoldStep<'_>,
    ) -> bool {
        match &envelope.payload {
            EventPayload::RunStarted {
                client_run_id,
                selection,
                agent,
                ..
            } => {
                let previous = match step {
                    FoldStep::Full { previous, .. } => previous,
                    FoldStep::Append => None,
                };
                // A run that records its agent records its prompt too; one
                // that does not runs on the prompt in force.
                if agent.is_some() {
                    self.fold.prompt_seq = Some(envelope.seq);
                }
                self.status = SessionStatus::Running;
                self.runs.insert(
                    run_id,
                    RunProjection {
                        id: run_id,
                        client_run_id: client_run_id.clone(),
                        input: None,
                        selection: selection.clone(),
                        // A run of history format 8 and older records its
                        // agent; the store's validator refuses one that
                        // does not.
                        agent: previous
                            .and_then(|previous| previous.runs.get(&run_id))
                            .map(|run| run.agent.clone())
                            .or_else(|| agent.as_deref().cloned().map(Arc::new))
                            .unwrap_or_else(|| self.creation_agent.clone()),
                        status: SessionStatus::Running,
                        final_text: None,
                        pending_calls: HashMap::new(),
                        ended_seq: None,
                        started_seq: envelope.seq,
                        last_attempt: None,
                        fallback_index: 0,
                        prompt_seq: self.fold.prompt_seq,
                    },
                );
            }
            EventPayload::ModelAttemptStarted {
                fallback_index,
                resolved_model,
                ..
            } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.last_attempt = Some(resolved_model.selection.clone());
                    run.fallback_index = *fallback_index;
                }
            }
            EventPayload::ModelFallback {
                to_fallback_index, ..
            } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.fallback_index = *to_fallback_index;
                }
            }
            EventPayload::SystemPromptComposed { .. } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.prompt_seq = Some(envelope.seq);
                }
            }
            // User input is prompt history, not a lifecycle transition.
            EventPayload::UserInputSubmitted { content, .. } => {
                if let Some(run) = self.runs.get_mut(&run_id)
                    && run.input.is_none()
                {
                    run.input = Some(content.clone());
                }
            }
            EventPayload::RunFinished { outcome } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    let status = outcome.status();
                    run.status = status;
                    run.ended_seq = Some(envelope.seq);
                    if let cookie_agent_protocol::Open::Known(
                        cookie_agent_protocol::RunOutcome::Completed { final_text, .. },
                    ) = outcome
                    {
                        run.final_text = final_text.clone();
                    }
                    self.status = status;
                }
            }
            EventPayload::ToolCallStarted { start } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    let tool = self
                        .fold
                        .tool_names
                        .get(&(start.owner.model_turn_seq, start.owner.content_index))
                        .cloned()
                        .unwrap_or_default();
                    if tool == "delegate_subagent" {
                        self.meta.last_agent_activity = Some(envelope.timestamp);
                    }
                    run.pending_calls.insert(start.tool_call_id, tool);
                }
            }
            EventPayload::ToolCallTerminated { termination } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.pending_calls.remove(&termination.tool_call_id);
                }
            }
            EventPayload::ModelTurnCommitted {
                model_turn_seq,
                resolved_model,
                turn,
                ..
            } => {
                let reported = &turn.usage;
                let total = self.usage.get_or_insert_with(Usage::default);
                add_usage(&mut total.input_tokens, reported.input_tokens);
                add_usage(
                    &mut total.input_tokens_no_cache,
                    reported.input_tokens_no_cache,
                );
                add_usage(
                    &mut total.input_tokens_cache_read,
                    reported.input_tokens_cache_read,
                );
                add_usage(
                    &mut total.input_tokens_cache_write,
                    reported.input_tokens_cache_write,
                );
                add_usage(&mut total.output_tokens, reported.output_tokens);
                add_usage(&mut total.output_tokens_text, reported.output_tokens_text);
                add_usage(
                    &mut total.output_tokens_reasoning,
                    reported.output_tokens_reasoning,
                );
                // An interrupted turn without observed tokens is not a
                // request the provider finished; every other turn counts.
                let interrupted_without_usage = turn.finish_reason
                    == cookie_agent_protocol::ModelFinishReason::Aborted
                    && !crate::usage::has_observed_tokens(reported);
                // An ACP agent's turn is one step of its round, whose usage
                // the agent reports once, with the round's last turn: a step
                // without tokens of its own is no request of its own.
                let acp_step_without_usage = resolved_model.provider_id.as_str()
                    == cookie_agent_protocol::ACP_MODEL_PROVIDER
                    && !crate::usage::has_observed_tokens(reported);
                let recorded_later = match step {
                    FoldStep::Full {
                        recorded_usage_turns,
                        ..
                    } => recorded_usage_turns.contains(model_turn_seq),
                    FoldStep::Append => false,
                };
                if !recorded_later && !interrupted_without_usage && !acp_step_without_usage {
                    crate::usage::record_stamped(
                        &mut self.usage_rollup,
                        resolved_model,
                        reported,
                        None,
                    );
                    if let Ok(model) = cookie_agent_protocol::ModelKey::new(
                        resolved_model.provider_id.clone(),
                        resolved_model.model_id.clone(),
                    ) {
                        let observation =
                            self.usage_rollup.by_model.get(&model).map_or(0, |rollup| {
                                rollup.observed.count.saturating_sub(1) as usize
                            });
                        self.fold
                            .provisional_usage
                            .insert(*model_turn_seq, ProvisionalUsage { model, observation });
                    }
                }
            }
            EventPayload::ModelUsageRecorded {
                model_turn_seq,
                resolved_model,
                usage: reported,
                estimated_cost_pico_usd,
                ..
            } => {
                if let Some(provisional) = self.fold.provisional_usage.get(model_turn_seq) {
                    if !unrecord_provisional(&mut self.usage_rollup, provisional) {
                        return false;
                    }
                    self.fold.provisional_usage.remove(model_turn_seq);
                }
                crate::usage::record_stamped(
                    &mut self.usage_rollup,
                    resolved_model,
                    reported,
                    *estimated_cost_pico_usd,
                );
            }
            EventPayload::InternalAgentUsageRecorded {
                resolved_model,
                usage: reported,
                estimated_cost_pico_usd,
                ..
            } => {
                crate::usage::record_stamped(
                    &mut self.usage_rollup,
                    resolved_model,
                    reported,
                    *estimated_cost_pico_usd,
                );
            }
            _ => {}
        }
        true
    }
}

/// How a run ended, or stands: [`SessionProjection::run_outcome`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutcome {
    pub status: SessionStatus,
    pub final_text: Option<String>,
}

impl SessionProjection {
    /// How `run` of this log stands, wherever it is. A run this projection holds
    /// answers at once. One it let go of ended long ago, and this reads the log
    /// for it, as an answer about an old run is rare: `None` is a run the log does
    /// not hold, and it costs a pass only once some run was let go.
    pub fn run_outcome(&self, run: RunId) -> Result<Option<RunOutcome>, EventLogError> {
        if let Some(held) = self.runs.get(&run) {
            return Ok(Some(RunOutcome {
                status: held.status,
                final_text: held.final_text.clone(),
            }));
        }
        if !self.fold.runs_let_go {
            return Ok(None);
        }
        let mut outcome = None;
        for event in self.log.history()? {
            let event = event?;
            if event.run_id != Some(run) {
                continue;
            }
            match &event.payload {
                EventPayload::RunStarted { .. } => {
                    outcome = Some(RunOutcome {
                        status: SessionStatus::Running,
                        final_text: None,
                    });
                }
                EventPayload::RunFinished {
                    outcome: finished, ..
                } => {
                    if let Some(known) = &mut outcome {
                        known.status = finished.status();
                        if let cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::RunOutcome::Completed { final_text, .. },
                        ) = finished
                        {
                            known.final_text.clone_from(final_text);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(outcome)
    }

    /// Folds an event just appended to this projection's log, tip included,
    /// refolding the log when the event cannot be applied in place.
    pub(super) fn observe_appended(&mut self, event: &StoredEvent) -> Result<(), SessionError> {
        match self.observe(event, FoldStep::Append) {
            Observed::Applied { .. } => {
                self.meta.last_event_seq = event.seq;
                self.meta.last_activity = event.timestamp;
            }
            Observed::NeedsRefold => *self = refold(self.log.clone(), Some(self))?,
        }
        Ok(())
    }
}

/// A usage rollup with what the wire leaves out of it and an appended turn needs:
/// each model's observations and their costs, and whether a sum overflowed.
pub(super) mod rollup_whole {
    use super::*;
    use serde::{Deserialize as _, Serialize as _};

    #[derive(serde::Deserialize, serde::Serialize)]
    struct Whole<R, M> {
        rollup: R,
        overflowed: bool,
        models: M,
    }

    type Model = (
        cookie_agent_protocol::ModelKey,
        cookie_agent_protocol::UsageObservations,
        bool,
    );

    pub(in super::super) fn serialize<S: serde::Serializer>(
        rollup: &UsageRollup,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Whole {
            rollup,
            overflowed: rollup.arithmetic_overflow,
            models: rollup
                .by_model
                .iter()
                .map(|(key, model)| (key, &model.observed, model.arithmetic_overflow))
                .collect::<Vec<_>>(),
        }
        .serialize(serializer)
    }

    pub(in super::super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<UsageRollup, D::Error> {
        let whole = Whole::<UsageRollup, Vec<Model>>::deserialize(deserializer)?;
        let mut rollup = whole.rollup;
        rollup.arithmetic_overflow = whole.overflowed;
        for (key, observed, overflowed) in whole.models {
            let model = rollup
                .by_model
                .get_mut(&key)
                .ok_or_else(|| serde::de::Error::custom("a model the rollup does not name"))?;
            model.observed = observed;
            model.arithmetic_overflow = overflowed;
        }
        Ok(rollup)
    }
}

/// Takes a provisionally counted turn back out of `rollup`, when it is still
/// the newest observation of its model and no arithmetic overflowed (which
/// would make the sums unrecoverable). `false` leaves `rollup` unchanged.
fn unrecord_provisional(rollup: &mut UsageRollup, provisional: &ProvisionalUsage) -> bool {
    if rollup.arithmetic_overflow {
        return false;
    }
    let Some(model) = rollup.by_model.get_mut(&provisional.model) else {
        return false;
    };
    if model.arithmetic_overflow || model.observed.count != provisional.observation as u64 + 1 {
        return false;
    }
    let Some(usage) = crate::usage::unobserve_latest(&mut model.observed) else {
        return false;
    };
    let take = |total: &mut u64, value: Option<u64>| {
        *total -= value.unwrap_or_default();
    };
    for totals in [
        (
            &mut model.input_tokens,
            &mut model.output_tokens,
            &mut model.reasoning_tokens,
            &mut model.cache_read_tokens,
            &mut model.cache_write_tokens,
            &mut model.request_count,
        ),
        (
            &mut rollup.input_tokens,
            &mut rollup.output_tokens,
            &mut rollup.reasoning_tokens,
            &mut rollup.cache_read_tokens,
            &mut rollup.cache_write_tokens,
            &mut rollup.request_count,
        ),
    ] {
        let (input, output, reasoning, cache_read, cache_write, requests) = totals;
        take(input, usage.input_tokens);
        take(output, usage.output_tokens);
        take(reasoning, usage.output_tokens_reasoning);
        take(cache_read, usage.input_tokens_cache_read);
        take(cache_write, usage.input_tokens_cache_write);
        *requests -= 1;
    }
    if model.observed.count == 0 {
        rollup.by_model.remove(&provisional.model);
    }
    true
}

/// Only restart-stable grants are folded into the approval store (§4.3): a grant
/// whose binding cannot survive a restart must not outlive the process that
/// earned it.
pub fn restart_stable_grant(grant: &cookie_agent_protocol::TreeApprovalGrant) -> bool {
    !grant.resources.is_empty()
        && grant.resources.iter().all(|resource| {
            resource.binding_lifetime
                == cookie_agent_protocol::PreparedBindingLifetime::RestartStable
        })
}

/// Whether a run status ends a run.
pub(super) fn is_terminal_status(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Interrupted
            | SessionStatus::Cancelled
    )
}

pub(super) fn terminal_run_of(
    run: Option<RunId>,
    payload: &EventPayload,
) -> Option<(RunId, SessionStatus)> {
    let status = payload.run_end_status()?;
    Some((run?, status))
}

pub(super) fn summary_from_projection(session: &SessionProjection) -> SessionSummary {
    SessionSummary {
        meta: session.meta.clone(),
        usage: session.usage.clone(),
        usage_rollup: session.usage_rollup.clone(),
    }
}

pub(super) fn fork_title(title: Option<&SessionTitle>) -> Result<SessionTitle, SessionError> {
    const SUFFIX: &str = " (fork)";
    let base = title.map_or("Untitled", SessionTitle::as_str);
    let max_base = SessionTitle::MAX_BYTES.saturating_sub(SUFFIX.len());
    let mut boundary = base.len().min(max_base);
    while !base.is_char_boundary(boundary) {
        boundary -= 1;
    }
    SessionTitle::new(format!("{}{SUFFIX}", &base[..boundary]))
        .map_err(|error| SessionError::InvalidForkTitle(error.to_string()))
}

pub(super) fn add_usage(total: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or_default().saturating_add(value));
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(super) static PROJECTION_FOLDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// See [`skip_reference_fold`].
#[cfg(any(test, feature = "test-support"))]
static SKIP_REFERENCE_FOLD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether two attachments name the same runtime capability at the same
/// workspace, whatever their names.
pub fn same_place(
    left: &cookie_agent_protocol::RuntimeAttachment,
    right: &cookie_agent_protocol::RuntimeAttachment,
) -> bool {
    left.runtime_id == right.runtime_id
        && left.capability == right.capability
        && left.workspace == right.workspace
}
