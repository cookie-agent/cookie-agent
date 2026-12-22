//! Format 8 stores lean records (`docs/site/specs/lean-session-log.md`): a
//! line leaves out its session, but on the first, and refers to what it
//! repeats. Every format-7 record is one format 8 reads as it is, so a
//! format-7 log is not converted at all: this step only finishes the chain
//! from older formats, whose converted lines keep their whole envelope.

use serde_json::Value;

use super::Step;

pub(super) fn convert(lines: Vec<Value>, _step: &mut Step<'_>) -> Result<Vec<Value>, String> {
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_format_7_log_is_read_as_it_is_and_older_ones_convert_through_it() {
        assert!(!super::super::convertible(7));
        assert!(cookie_agent_protocol::is_current_history_format(7));
        assert!(super::super::convertible(6));
        let mut expected = vec![
            json!({"session_id": "s", "payload": {"type": "session_created", "history_format": 7}}),
            json!({"session_id": "s", "payload": {"type": "unknown_event"}}),
        ];
        let converted = super::super::convert(7, expected.clone(), None).unwrap();
        expected[0]["payload"]["history_format"] =
            json!(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT);
        assert_eq!(converted.log, expected);
    }
}
