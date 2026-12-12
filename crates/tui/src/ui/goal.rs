//! Shared goal presentation for the details and transcript.

use cookie_agent_protocol::{GoalRequirementStatus, GoalState, GoalStatus};
use ratatui::style::Style;

use crate::theme::Theme;

pub(super) fn goal_progress(goal: &GoalState) -> Option<(usize, usize)> {
    (!goal.requirements.is_empty()).then(|| {
        let met = goal
            .requirements
            .iter()
            .filter(|item| item.status == GoalRequirementStatus::Completed)
            .count();
        (met, goal.requirements.len())
    })
}

pub(super) fn requirement_display(
    status: GoalRequirementStatus,
    theme: &Theme,
) -> (&'static str, &'static str, Style) {
    match status {
        GoalRequirementStatus::Pending => ("[ ]", "Pending", theme.muted()),
        GoalRequirementStatus::InProgress => ("[~]", "In progress", theme.accent()),
        GoalRequirementStatus::Completed => ("[x]", "Met", theme.tool_success()),
        GoalRequirementStatus::Unknown => ("[ ]", "Unknown", theme.muted()),
    }
}

pub(super) fn reason_heading(goal: &GoalState) -> &'static str {
    match goal.status {
        GoalStatus::Completed => "Completion evidence",
        GoalStatus::Blocked => "Needs your input",
        _ => "Previous blocker",
    }
}
