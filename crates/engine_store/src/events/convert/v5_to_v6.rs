//! Format 6 fences off writers that do not track artifact ownership.
//! The conversion chain stamps the new format. The tree migration, not
//! this pure step, builds and validates ownership under the owner lock.

use serde_json::Value;

use super::Step;

pub(super) fn convert(lines: Vec<Value>, _step: &mut Step<'_>) -> Result<Vec<Value>, String> {
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_artifact_ownership_format_changes_only_the_creation_stamp() {
        let mut expected = vec![
            json!({"payload": {"type": "session_created", "history_format": 5, "future": 1}}),
            json!({"payload": {"type": "unknown_event", "value_blob": "preserve"}}),
        ];
        assert!(super::super::convertible(5));
        let converted = super::super::convert(5, expected.clone(), None).unwrap();
        expected[0]["payload"]["history_format"] =
            json!(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT);
        assert_eq!(converted.log, expected);
        assert!(converted.moved.is_empty());
        assert!(converted.obsolete.is_empty());
    }
}
