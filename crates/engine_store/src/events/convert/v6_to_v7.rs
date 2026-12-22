//! Format 7 renames the goal checklist to requirements and gives each item a
//! status. Past conversations, lifecycle decisions, and event times are kept.

use serde_json::{Value, json};

use super::Step;

pub(super) fn convert(mut lines: Vec<Value>, _step: &mut Step<'_>) -> Result<Vec<Value>, String> {
    for line in &mut lines {
        let Some(payload) = line.get_mut("payload").and_then(Value::as_object_mut) else {
            continue;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("goal_activated") => {
                // Activation used to be empty and rely on reminder coverage
                // for introduction, even when initiated by an agent.
                payload.insert("requirements".into(), json!([]));
                payload.insert("introduced".into(), json!(false));
            }
            Some("goal_checklist_revised") => {
                let Some(items) = payload.get("items").and_then(Value::as_array) else {
                    continue;
                };
                let requirements = items
                    .iter()
                    .map(|item| {
                        let mut requirement = item.as_object()?.clone();
                        let completed = requirement.remove("finished")?.as_bool()?;
                        requirement.insert(
                            "status".into(),
                            json!(if completed { "completed" } else { "pending" }),
                        );
                        Some(Value::Object(requirement))
                    })
                    .collect::<Option<Vec<_>>>();
                if let Some(requirements) = requirements {
                    payload.remove("items");
                    payload.insert("requirements".into(), Value::Array(requirements));
                }
            }
            _ => {}
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        GoalId, GoalReminderKind, GoalRequirementStatus, GoalStatus, SessionId, StoredEvent,
    };
    use serde_json::json;

    use crate::goal_projection::GoalProducerProjection;

    #[test]
    fn goal_history_conversion_preserves_paused_revisions_and_completion() {
        let goal_id = GoalId::new_v7();
        let session_id = SessionId::new_v7();
        let at = |seq| jiff::Timestamp::new(seq, 0).unwrap();
        let event = |seq, payload| json!({"session_id":session_id,"run_id":null,"seq":seq,"timestamp":at(seq),"payload":payload});
        let untouched = event(
            7,
            json!({"type":"unknown_event","items":[{"finished":true}]}),
        );
        let lines = vec![
            event(1, json!({"type":"session_created","history_format":6})),
            event(
                2,
                json!({"type":"goal_activated","goal_id":goal_id,"objective":"Ship","revision":0}),
            ),
            event(
                3,
                json!({"type":"goal_lifecycle_changed","goal_id":goal_id,"status":"paused","revision":1}),
            ),
            event(
                4,
                json!({"type":"goal_checklist_revised","goal_id":goal_id,"items":[{"description":"Verify","finished":false,"future_member":true}],"revision":2}),
            ),
            event(
                5,
                json!({"type":"goal_checklist_revised","goal_id":goal_id,"items":[{"description":"Verify","finished":true}],"revision":3}),
            ),
            event(
                6,
                json!({"type":"goal_lifecycle_changed","goal_id":goal_id,"status":"completed","revision":4}),
            ),
            untouched.clone(),
        ];
        let converted = super::super::convert(6, lines, None).unwrap();
        assert_eq!(
            super::super::history_format(&converted.log[0]),
            Some(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT)
        );
        assert_eq!(converted.log[6], untouched);
        assert_eq!(
            converted.log[3]["payload"]["requirements"][0]["future_member"],
            true
        );
        let events: Vec<StoredEvent> = converted.log[1..6]
            .iter()
            .map(|line| serde_json::from_value(line.clone()).unwrap())
            .collect();
        let paused = GoalProducerProjection::from_events(&events[..3]);
        let pending = paused.goal.as_ref().unwrap();
        assert_eq!(pending.status, GoalStatus::Paused);
        assert_eq!(
            pending.requirements[0].status,
            GoalRequirementStatus::Pending
        );
        assert_eq!(
            paused.next_reminder_kind(goal_id),
            GoalReminderKind::Started
        );
        let projection = GoalProducerProjection::from_events(&events);
        assert!(projection.invalid.is_empty());
        let goal = projection.goal.unwrap();
        assert_eq!(goal.goal_id, goal_id);
        assert_eq!(goal.status, GoalStatus::Completed);
        assert_eq!(
            goal.requirements[0].status,
            GoalRequirementStatus::Completed
        );
        assert_eq!(goal.revision, 4);
        assert_eq!(goal.reason, None);
        assert_eq!(goal.started_at, at(2));
        assert_eq!(goal.updated_at, at(6));
    }
}
