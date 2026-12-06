//! History format 3 to 4 (`docs/site/specs/tool-naming.md` section 5.2).
//!
//! Three permission actions were renamed and one removed: `webfetch` is
//! `web_fetch`, `delegate` is `subagent`, `attach` is `machine`, and
//! `list_runtimes` has no rules, since the tool declares no permission. A
//! format-3 log holds rules with the old names in the agent snapshots of
//! `session_created`, `run_started`, and `delegation_reserved`, in session
//! overlays, and in approval grants. Every object with an `action` member
//! and an `effect` or `resource` member is a rule or a rule-like record:
//! its action is renamed, and a `list_runtimes` one is dropped from the list
//! that holds it. Nothing else in a line changes, and a line without such an
//! object is copied unchanged.

use serde_json::Value;

use super::Step;

pub(super) fn convert(mut lines: Vec<Value>, _step: &mut Step<'_>) -> Result<Vec<Value>, String> {
    for line in &mut lines {
        if let Some(payload) = line.get_mut("payload") {
            rename_actions(payload);
        }
    }
    Ok(lines)
}

/// The format-4 name of a format-3 action, or `None` for an action whose
/// rules go.
fn renamed(action: &str) -> Option<&str> {
    match action {
        "webfetch" => Some("web_fetch"),
        "delegate" => Some("subagent"),
        "attach" => Some("machine"),
        "list_runtimes" => None,
        other => Some(other),
    }
}

/// The action of `value` when it is a rule-like object: an `action` string
/// beside an `effect` or a `resource`.
fn rule_action(value: &Value) -> Option<&str> {
    let object = value.as_object()?;
    if !(object.contains_key("effect") || object.contains_key("resource")) {
        return None;
    }
    object.get("action")?.as_str()
}

/// Renames the actions of every rule below `value`, dropping the rules
/// whose action is gone from the lists that hold them.
pub fn rename_actions(value: &mut Value) {
    match value {
        Value::Array(items) => {
            items.retain(|item| rule_action(item).is_none_or(|action| renamed(action).is_some()));
            items.iter_mut().for_each(rename_actions);
        }
        Value::Object(object) => {
            let new_name = object
                .get("action")
                .and_then(Value::as_str)
                .filter(|_| object.contains_key("effect") || object.contains_key("resource"))
                .and_then(|action| renamed(action).filter(|name| *name != action))
                .map(str::to_owned);
            if let Some(name) = new_name {
                object.insert("action".to_owned(), Value::String(name));
            }
            object.values_mut().for_each(rename_actions);
        }
        _ => {}
    }
}
