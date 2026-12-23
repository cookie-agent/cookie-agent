//! What a session list shows about each session's activity: waiting for the
//! user's answer, running, waiting on a producer, a problem with its last
//! run, or nothing.

use cookie_agent_protocol::{HeldReason, NeedsYou, Open, SessionMeta, SessionStatus, WaitingOn};

/// A session's activity as a session row shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionActivity {
    /// An approval or an agent's question waits for the user's answer, in
    /// the session or a session below it (`SessionMeta::needs_you`, in its
    /// order). It takes precedence over everything else: a run that asks
    /// goes on only once the user answers.
    NeedsYou(Vec<NeedsYou>),
    /// A run is going and nothing waits for the user. It takes precedence over everything else: a running
    /// session shows as running whatever it waits on.
    Running,
    /// No run is going and the session's automatic runs are held
    /// (`docs/site/specs/held-sessions.md`): it waits for the user to resume
    /// it. It takes precedence over waiting, which the hold stops.
    Held(Open<HeldReason>),
    /// No run is going, and these producers will start the next one without
    /// the user, in `SessionMeta::waiting_on` order. Waiting takes
    /// precedence over a problem with the last run, since the session will
    /// run again.
    Waiting(Vec<WaitingOn>),
    /// The last run failed, was cancelled, or was interrupted, and nothing
    /// will wake the session.
    Problem(SessionStatus),
    /// Idle or completed with nothing to wait on: a row shows no activity.
    None,
}

/// What a session row shows for `meta`: [`SessionActivity::NeedsYou`] over
/// [`SessionActivity::Running`] over [`SessionActivity::Waiting`] over
/// [`SessionActivity::Problem`]. A status this build does not know shows as
/// no activity.
#[must_use]
pub fn session_activity(meta: &SessionMeta) -> SessionActivity {
    if !meta.needs_you.is_empty() {
        return SessionActivity::NeedsYou(meta.needs_you.clone());
    }
    if meta.status == SessionStatus::Running {
        return SessionActivity::Running;
    }
    if let Some(reason) = &meta.held {
        return SessionActivity::Held(reason.clone());
    }
    if !meta.waiting_on.is_empty() {
        return SessionActivity::Waiting(meta.waiting_on.clone());
    }
    match meta.status {
        SessionStatus::Failed | SessionStatus::Cancelled | SessionStatus::Interrupted => {
            SessionActivity::Problem(meta.status)
        }
        SessionStatus::Idle
        | SessionStatus::Running
        | SessionStatus::Completed
        | SessionStatus::Unknown => SessionActivity::None,
    }
}

/// Whether a session is at work: running, waiting on a producer that will
/// start its next run, or waiting for the user's answer to go on. A held
/// session waits for the user and is not. A folded project section still
/// shows these.
#[must_use]
pub fn session_at_work(meta: &SessionMeta) -> bool {
    matches!(
        session_activity(meta),
        SessionActivity::NeedsYou(_) | SessionActivity::Running | SessionActivity::Waiting(_)
    )
}

/// Whether a session between turns is waiting for a background call or a
/// subagent. A held session cannot wake on its own. Other producers (such as
/// scheduled prompts) do not by themselves keep a delegation tree visible.
#[must_use]
pub fn session_waits_on_background_work(meta: &SessionMeta) -> bool {
    meta.status != SessionStatus::Running
        && meta.held.is_none()
        && meta
            .waiting_on
            .iter()
            .any(|kind| matches!(kind, WaitingOn::BackgroundCall | WaitingOn::Subagent))
}

/// A turn or background work that keeps a subagent visible.
#[must_use]
pub fn session_has_live_work(meta: &SessionMeta) -> bool {
    meta.status == SessionStatus::Running || session_waits_on_background_work(meta)
}

/// What a row waiting for the user says of it: `waiting for your approval`,
/// `waiting for your answer`, or both, in `kinds` order.
#[must_use]
pub fn needs_you_label(kinds: &[NeedsYou]) -> String {
    let mut names = Vec::<&str>::new();
    for kind in kinds {
        let name = match kind {
            NeedsYou::Approval => "approval",
            NeedsYou::Question => "answer",
            NeedsYou::Unknown => "input",
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    format!("waiting for your {}", names.join(" and "))
}

/// What a waiting row's tooltip says: `waiting on: goal, background call`,
/// each kind once, in `kinds` order.
#[must_use]
pub fn waiting_label(kinds: &[WaitingOn]) -> String {
    format!("waiting on: {}", waiting_subject(kinds))
}

/// An active goal waits for live producers, not its own reminder or a
/// scheduled prompt. Return just the subject to follow the Waiting label.
#[must_use]
pub fn goal_waiting(meta: &SessionMeta) -> Option<String> {
    let SessionActivity::Waiting(mut kinds) = session_activity(meta) else {
        return None;
    };
    kinds.retain(|kind| !matches!(kind, WaitingOn::Goal | WaitingOn::ScheduledJob));
    (!kinds.is_empty()).then(|| waiting_subject(&kinds))
}

fn waiting_subject(kinds: &[WaitingOn]) -> String {
    let mut names = Vec::<&str>::new();
    for kind in kinds {
        let name = match kind {
            WaitingOn::Goal => "goal",
            WaitingOn::BackgroundCall => "background call",
            WaitingOn::Subagent => "subagent",
            WaitingOn::ExternalProducer => "external producer",
            WaitingOn::ScheduledJob => "scheduled job",
            WaitingOn::Unknown => "another producer",
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

#[cfg(test)]
pub(crate) mod tests {
    use cookie_agent_protocol::{HeldReason, Open, SessionMeta, SessionStatus, WaitingOn};

    use super::{SessionActivity, session_activity, session_at_work, waiting_label};

    pub(crate) fn meta(status: SessionStatus, waiting_on: &[WaitingOn]) -> SessionMeta {
        let revision = format!("sha256:{}", "a".repeat(64));
        let mut meta: SessionMeta = serde_json::from_value(serde_json::json!({
            "session_id": "018f0000-0000-7000-8000-000000000001",
            "origin": {"type": "root"},
            "short_id": null,
            "cwd_identity": "/workspace",
            "creation_selection": {
                "agent": "primary",
                "model": {"model": "provider/model", "variant": null},
                "preset": null
            },
            "runtime_revision": revision,
            "catalog_revision": revision,
            "provider_state_revision": revision,
            "model_revision": revision,
            "agent_revision": revision,
            "recipe_registry_revision": revision,
            "manifest_revision": revision,
            "title": null,
            "title_updated_seq": 0,
            "last_event_seq": 1,
            "last_activity": "2026-10-21T12:00:00Z",
            "status": status,
            "skipped_events": []
        }))
        .expect("session metadata");
        meta.waiting_on = waiting_on.to_vec();
        meta
    }

    #[test]
    fn goal_waiting_excludes_self_and_scheduled_jobs_and_respects_holds() {
        let mut session = meta(
            SessionStatus::Idle,
            &[WaitingOn::Goal, WaitingOn::ScheduledJob],
        );
        assert!(super::goal_waiting(&session).is_none());
        session.waiting_on.push(WaitingOn::ExternalProducer);
        assert!(super::goal_waiting(&session).is_some());
        session.status = SessionStatus::Running;
        assert!(super::goal_waiting(&session).is_none());
        session.status = SessionStatus::Idle;
        session.held = Some(Open::Known(HeldReason::Stopped {}));
        assert!(super::goal_waiting(&session).is_none());
    }

    #[test]
    fn held_beats_waiting_and_running_beats_held() {
        let stopped = Open::Known(HeldReason::Stopped {});
        let mut held = meta(SessionStatus::Cancelled, &[WaitingOn::Goal]);
        held.held = Some(stopped.clone());
        assert_eq!(session_activity(&held), SessionActivity::Held(stopped));
        held.status = SessionStatus::Running;
        assert_eq!(session_activity(&held), SessionActivity::Running);
    }

    #[test]
    fn running_and_waiting_sessions_are_at_work_and_a_held_one_is_not() {
        assert!(session_at_work(&meta(SessionStatus::Running, &[])));
        assert!(session_at_work(&meta(
            SessionStatus::Idle,
            &[WaitingOn::Goal]
        )));
        assert!(!session_at_work(&meta(SessionStatus::Idle, &[])));
        assert!(!session_at_work(&meta(SessionStatus::Failed, &[])));
        let mut held = meta(SessionStatus::Cancelled, &[WaitingOn::BackgroundCall]);
        held.held = Some(Open::Known(HeldReason::Stopped {}));
        assert!(!session_at_work(&held));
    }

    #[test]
    fn running_beats_waiting_beats_a_problem() {
        let goal = [WaitingOn::Goal];
        assert_eq!(
            session_activity(&meta(SessionStatus::Running, &goal)),
            SessionActivity::Running
        );
        assert_eq!(
            session_activity(&meta(SessionStatus::Running, &[])),
            SessionActivity::Running
        );
        for status in [
            SessionStatus::Idle,
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Cancelled,
            SessionStatus::Interrupted,
        ] {
            assert_eq!(
                session_activity(&meta(
                    status,
                    &[WaitingOn::BackgroundCall, WaitingOn::Subagent]
                )),
                SessionActivity::Waiting(vec![WaitingOn::BackgroundCall, WaitingOn::Subagent]),
                "{status:?}"
            );
        }
        // A kind from a newer daemon still waits.
        assert_eq!(
            session_activity(&meta(SessionStatus::Completed, &[WaitingOn::Unknown])),
            SessionActivity::Waiting(vec![WaitingOn::Unknown])
        );
    }

    #[test]
    fn only_a_failed_cancelled_or_interrupted_run_is_a_problem() {
        for status in [
            SessionStatus::Failed,
            SessionStatus::Cancelled,
            SessionStatus::Interrupted,
        ] {
            assert_eq!(
                session_activity(&meta(status, &[])),
                SessionActivity::Problem(status)
            );
        }
        for status in [
            SessionStatus::Idle,
            SessionStatus::Completed,
            SessionStatus::Unknown,
        ] {
            assert_eq!(
                session_activity(&meta(status, &[])),
                SessionActivity::None,
                "{status:?}"
            );
        }
    }

    #[test]
    fn a_waiting_rows_tooltip_names_each_kind_once() {
        assert_eq!(
            waiting_label(&[WaitingOn::Goal, WaitingOn::BackgroundCall, WaitingOn::Goal]),
            "waiting on: goal, background call"
        );
        assert_eq!(
            waiting_label(&[WaitingOn::Subagent, WaitingOn::ExternalProducer]),
            "waiting on: subagent, external producer"
        );
    }
}
