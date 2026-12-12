use crate::ui::transcript::*;
use cookie_agent_protocol::GoalRequirementStatus;

use crate::markdown::PlainHighlighter;

use crate::state::SessionState;

use super::support::*;

#[test]
fn goal_rows_are_visible_even_at_the_error_event_level() {
    let goal = test_goal(
        GoalStatus::Active,
        vec![
            goal_item("Render the objective", GoalRequirementStatus::Completed),
            goal_item("Verify narrow panes", GoalRequirementStatus::InProgress),
        ],
    );
    let state = SessionState {
        transcript: vec![TranscriptItem::Goal {
            id: 1,
            seq: 7,
            activation: false,
            goal: goal.clone(),
        }],
        ..SessionState::default()
    };
    let layout = transcript_layout_with_level(
        &state,
        None,
        48,
        &Theme::default(),
        &PlainHighlighter,
        crate::state::EventLevel::Error,
    );
    let rendered = snapshot_lines(&layout.lines);
    assert!(rendered.contains("◆─ Goal"));
    assert!(rendered.contains(&goal.objective));
    assert!(rendered.contains("1/2"));
    assert!(rendered.contains("Render the objective"));
    assert!(rendered.contains("Verify narrow panes"));
}

#[test]
fn goal_activation_action_fits_narrow_viewports() {
    let mut goal = test_goal(GoalStatus::Active, Vec::new());
    goal.objective = "finish  the parser\nthen verify a-very-long-objective-token".into();
    for width in [0, 1, 3, 7, 8, 18, 80] {
        let lines = goal_activation_layout(&goal, width, &Theme::default());
        assert!(lines.iter().all(|line| line.width() <= usize::from(width)));
        if width == 0 {
            assert!(lines.is_empty());
        }
    }
}

#[test]
fn goal_rows_preserve_duplicate_descriptions_and_status_order() {
    let goal = test_goal(
        GoalStatus::Active,
        vec![
            goal_item("Repeat verification", GoalRequirementStatus::Pending),
            goal_item("Repeat verification", GoalRequirementStatus::InProgress),
            goal_item("Repeat verification", GoalRequirementStatus::Completed),
        ],
    );
    let rendered = snapshot_lines(&goal_layout(&goal, 60, &Theme::default()));
    assert!(rendered.contains("1/3"));
    assert_eq!(rendered.matches("Repeat verification").count(), 3);
    let unfinished = rendered
        .find("[ ] Repeat verification")
        .expect("unfinished item");
    let finished = rendered
        .find("[x] Repeat verification")
        .expect("finished item");
    let in_progress = rendered
        .find("[~] Repeat verification")
        .expect("in-progress item");
    assert!(unfinished < in_progress && in_progress < finished);
}

#[test]
fn goal_rows_show_reason_without_claiming_progress_for_empty_lists() {
    for status in [
        GoalStatus::Blocked,
        GoalStatus::Completed,
        GoalStatus::Cancelled,
    ] {
        let goal = GoalState {
            reason: Some("Reference to a result\nA second line of context".into()),
            ..test_goal(status, Vec::new())
        };
        let rendered = snapshot_lines(&goal_layout(&goal, 60, &Theme::default()));
        assert!(rendered.contains(goal_status_label(status)));
        let first = rendered.find("Reference to a result").unwrap();
        let second = rendered.find("A second line of context").unwrap();
        assert!(first < second);
        assert!(!rendered.contains("0/0"));
    }
}
