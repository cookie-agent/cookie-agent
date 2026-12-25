use std::sync::Arc;

use super::StoredEvent;

/// The events of root session number `root` of a golden scenario of history
/// format 7, as clients receive them. Its snapshot supplies the wire records
/// wherever the log externalized values.
pub(crate) fn golden_events(scenario: &str, root: usize) -> Vec<Arc<StoredEvent>> {
    let scenario = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures/history/7")
        .join(scenario);
    let snapshot: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scenario.join("snapshot.json")).expect("a golden snapshot"),
    )
    .expect("the golden snapshot decodes");
    let tree = &snapshot["trees"][root];
    let root = tree["root"].as_str().expect("a root session ID");
    let session = tree["sessions"]
        .as_array()
        .expect("session snapshots")
        .iter()
        .find(|session| session["session_id"].as_str() == Some(root))
        .expect("a root session snapshot");
    let wire = &session["events"];
    let unlike = wire["unlike_log"].as_array().expect("wire differences");
    let count = usize::try_from(wire["count"].as_u64().expect("event count")).unwrap();
    std::fs::read_to_string(scenario.join(root).join("events.jsonl"))
        .expect("the golden log")
        .lines()
        .take(count)
        .map(|line| {
            let stored: serde_json::Value = serde_json::from_str(line).expect("a stored record");
            let event = unlike
                .iter()
                .find(|event| event["seq"] == stored["seq"])
                .unwrap_or(&stored);
            Arc::new(serde_json::from_value(event.clone()).expect("a wire event"))
        })
        .collect()
}
