//! The root session's goal: `/goal` and the goal bar. Only durable
//! `goal_*` events change the projection the bar reads; an answer only
//! says how the command went.

use cookie_agent_client_state::activity::goal_waiting;
use cookie_agent_protocol::{
    GoalLifecycleAction, GoalState, SessionGoalGetParams, SessionGoalLifecycleParams,
    SessionGoalSetParams,
};
use leptos::{prelude::*, task::spawn_local};

use super::{Panel, Workspace};
use crate::goal::{GoalCommand, needs_selection};

impl Workspace {
    /// Whether the viewed session is the root of its tree, where goals
    /// live.
    pub fn viewing_root(self) -> bool {
        let Some(session_id) = self.selected.get() else {
            return false;
        };
        !self.new_session.get()
            && self.tree_root.get().is_none_or(|root| root == session_id)
            && self.sessions.with(|sessions| {
                sessions
                    .iter()
                    .find(|session| session.session_id == session_id)
                    .is_none_or(|session| {
                        matches!(session.origin, cookie_agent_protocol::SessionOrigin::Root)
                    })
            })
    }

    /// The viewed root session's goal.
    pub fn goal(self) -> Option<GoalState> {
        if !self.viewing_root() {
            return None;
        }
        let session_id = self.selected.get()?;
        self.with_store(|store| store.sessions.get(&session_id)?.goal.clone())
    }

    pub fn goal_wait(self) -> Option<String> {
        // The transcript may already know a run has started, before its
        // session-list metadata catches up.
        if self.viewed.with(|view| view.running) {
            return None;
        }
        self.viewed_meta(goal_waiting).flatten()
    }

    /// Why a goal command cannot run in this view, if it cannot.
    fn goal_blocker(self) -> Option<&'static str> {
        let session_id = self.selected.get_untracked()?;
        if !self.viewing_root() {
            return Some("goal commands are only available in root sessions");
        }
        if self
            .read_only
            .with_untracked(|read_only| read_only.contains_key(&session_id))
        {
            return Some("cannot change a goal in a read-only session");
        }
        None
    }

    /// Opens the goal sheet, sets an objective, or pauses, resumes, or
    /// cancels the goal.
    pub fn goal_command(self, command: GoalCommand) {
        if self.selected.get_untracked().is_none() || self.new_session.get_untracked() {
            self.status
                .set("select a root session before setting a goal".into());
            return;
        }
        if command == GoalCommand::Show {
            self.panel.set(Some(Panel::Goal));
            return;
        }
        if let Some(reason) = self.goal_blocker() {
            self.status.set(reason.into());
            return;
        }
        let (Some(client), Some(session_id)) = (self.client(), self.selected.get_untracked())
        else {
            return;
        };
        let wants_selection = match &command {
            GoalCommand::Objective(_) => true,
            GoalCommand::Lifecycle(action) => needs_selection(*action),
            GoalCommand::Show => false,
        };
        let selection = if wants_selection && !self.is_guest() {
            let Some(selection) = self.draft.get_untracked() else {
                self.status
                    .set("select an agent and model before activating or resuming a goal".into());
                return;
            };
            Some(selection)
        } else {
            None
        };
        spawn_local(async move {
            let result = match command {
                GoalCommand::Objective(objective) => client
                    .set_session_goal(SessionGoalSetParams {
                        session: session_id,
                        objective,
                        selection,
                    })
                    .await
                    .map(|result| result.goal)
                    .map_err(|error| crate::errors::describe_full(&error)),
                GoalCommand::Lifecycle(action) => {
                    lifecycle(&client, session_id, action, selection).await
                }
                GoalCommand::Show => return,
            };
            if let Err(error) = result
                && self.selected.get_untracked() == Some(session_id)
            {
                self.status.set(format!("goal command failed: {error}"));
            }
        });
    }
}

/// Pauses, resumes, or cancels the session's goal at the revision the
/// daemon has now.
async fn lifecycle(
    client: &cookie_agent_protocol_transport::Client,
    session_id: cookie_agent_protocol::SessionId,
    action: GoalLifecycleAction,
    selection: Option<cookie_agent_protocol::RunSelection>,
) -> Result<GoalState, String> {
    let goal = client
        .get_session_goal(SessionGoalGetParams {
            session: session_id,
        })
        .await
        .map_err(|error| crate::errors::describe_full(&error))?
        .goal
        .ok_or_else(|| "no goal is set for this session".to_owned())?;
    client
        .change_session_goal_lifecycle(SessionGoalLifecycleParams {
            session: session_id,
            goal_id: goal.goal_id,
            expected_revision: goal.revision,
            action,
            selection,
        })
        .await
        .map(|result| result.goal)
        .map_err(|error| crate::errors::describe_full(&error))
}
