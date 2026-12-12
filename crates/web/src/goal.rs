//! The root session's goal: what the goal sheet asks for, and which
//! lifecycle actions the goal bar offers, as the TUI's bar does.

use cookie_agent_protocol::{GoalItem, GoalLifecycleAction, GoalRequirementStatus, GoalStatus};

/// What the goal sheet or bar asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GoalCommand {
    /// Show the goal and its controls.
    Show,
    /// Set a new objective.
    Objective(String),
    /// Pause, resume, or cancel the goal.
    Lifecycle(GoalLifecycleAction),
}

/// The lifecycle actions a goal in `status` offers; none in a read-only
/// session.
pub fn goal_actions(status: GoalStatus, read_only: bool) -> &'static [GoalLifecycleAction] {
    if read_only {
        return &[];
    }
    match status {
        GoalStatus::Active => &[GoalLifecycleAction::Pause, GoalLifecycleAction::Cancel],
        GoalStatus::Paused | GoalStatus::Blocked => {
            &[GoalLifecycleAction::Resume, GoalLifecycleAction::Cancel]
        }
        GoalStatus::Completed | GoalStatus::Cancelled => &[],
    }
}

pub fn action_label(action: GoalLifecycleAction) -> &'static str {
    match action {
        GoalLifecycleAction::Pause => "Pause",
        GoalLifecycleAction::Resume => "Resume",
        GoalLifecycleAction::Cancel => "Cancel",
    }
}

pub fn goal_progress(requirements: &[GoalItem]) -> Option<(usize, usize)> {
    (!requirements.is_empty()).then(|| {
        (
            requirements
                .iter()
                .filter(|item| item.status == GoalRequirementStatus::Completed)
                .count(),
            requirements.len(),
        )
    })
}

pub fn requirement_mark(
    status: GoalRequirementStatus,
) -> (icondata::Icon, &'static str, &'static str) {
    match status {
        GoalRequirementStatus::Pending => (icondata::LuCircle, "Pending", "text-muted"),
        GoalRequirementStatus::Unknown => (icondata::LuCircleHelp, "Unknown", "text-muted"),
        GoalRequirementStatus::InProgress => (icondata::LuCircleDot, "In progress", "text-accent"),
        GoalRequirementStatus::Completed => (icondata::LuCircleCheck, "Met", "text-ok"),
    }
}

/// Whether `action` needs the draft's agent and model: resuming runs the
/// goal again.
pub fn needs_selection(action: GoalLifecycleAction) -> bool {
    action == GoalLifecycleAction::Resume
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{GoalLifecycleAction, GoalStatus};

    use super::{goal_actions, goal_progress};

    #[test]
    fn the_bar_offers_what_the_goal_status_allows() {
        assert_eq!(
            goal_actions(GoalStatus::Active, false),
            [GoalLifecycleAction::Pause, GoalLifecycleAction::Cancel]
        );
        assert_eq!(
            goal_actions(GoalStatus::Paused, false),
            [GoalLifecycleAction::Resume, GoalLifecycleAction::Cancel]
        );
        assert_eq!(
            goal_actions(GoalStatus::Blocked, false),
            [GoalLifecycleAction::Resume, GoalLifecycleAction::Cancel]
        );
        assert!(goal_actions(GoalStatus::Completed, false).is_empty());
        assert!(goal_actions(GoalStatus::Active, true).is_empty());
    }

    #[test]
    fn only_completed_requirements_count_as_met() {
        use cookie_agent_protocol::{GoalItem, GoalRequirementStatus::*};

        let requirements =
            [Completed, InProgress, InProgress, Pending, Unknown].map(|status| GoalItem {
                description: "a requirement".into(),
                status,
            });
        assert_eq!(goal_progress(&requirements), Some((1, 5)));
        assert_eq!(goal_progress(&requirements[..1]), Some((1, 1)));
        assert_eq!(goal_progress(&[]), None);
    }
}
