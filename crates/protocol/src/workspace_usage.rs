//! Workspace usage reporting (client protocol 3.6.0).

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AgentId, ModelKey, ProjectId};

pub const WORKSPACE_USAGE_METHOD: &str = "workspace.usage";

/// Requests usage over a bounded window of UTC calendar days.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceUsageParams {
    /// How many days to include, counting today (1 through 30).
    #[schemars(range(min = 1, max = 30))]
    pub days: u8,
}

/// Usage aggregated by day, project, agent, and model.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct WorkspaceUsageResult {
    /// The daemon's current UTC date as `YYYY-MM-DD`.
    pub today: String,
    /// When collection began; earlier work is not included.
    pub collection_started_at: Timestamp,
    /// The last successful disk checkpoint, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpointed_at: Option<Timestamp>,
    /// Whether the collector writes snapshots.
    pub snapshots_enabled: bool,
    /// A snapshot diagnostic, if any; does not prevent live reporting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_error: Option<String>,
    pub rows: Vec<WorkspaceUsageRow>,
}

/// One usage bucket for a UTC date and attribution tuple.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct WorkspaceUsageRow {
    /// The completion date in UTC as `YYYY-MM-DD`.
    pub day: String,
    /// The project at observation time, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    pub agent: AgentId,
    /// The attributed model, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelKey>,
    pub totals: WorkspaceUsageTotals,
}

/// Additive totals. An absent cost or token sum means it was not observed,
/// not that its value was zero; sums can be partial.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct WorkspaceUsageTotals {
    /// Completed native requests and external agent rounds.
    pub completions: u64,
    /// Completions with observed token usage.
    pub token_reports: u64,
    /// Completions with either an estimated or reported cost, including zero.
    pub priced: u64,
    /// Completions with token usage but no price.
    pub unpriced: u64,
    /// Completions with neither token usage nor price.
    pub not_reported: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_cost_usd: Option<f64>,
    /// Inclusive input, which can already include the cache splits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Inclusive output, which can already include reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Cache-read numerator from completions with comparable read and input counts.
    pub cache_rate_read_tokens: u64,
    /// Inclusive-input denominator for the same completions; zero means no rate.
    pub cache_rate_input_tokens: u64,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn absent_workspace_usage_capability_means_false() {
        let status: crate::DaemonStatus =
            serde_json::from_value(json!({"phase": "ready"})).unwrap();
        assert!(!status.workspace_usage);
        assert!(
            serde_json::to_value(&status)
                .unwrap()
                .get("workspace_usage")
                .is_none()
        );

        let status = crate::DaemonStatus {
            workspace_usage: true,
            ..status
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap()["workspace_usage"],
            true
        );
    }

    #[test]
    fn totals_distinguish_unobserved_values_from_zero_and_tolerate_new_fields() {
        let totals = WorkspaceUsageTotals {
            estimated_cost_usd: Some(0.0),
            input_tokens: Some(0),
            ..WorkspaceUsageTotals::default()
        };
        let mut wire = serde_json::to_value(&totals).unwrap();
        assert_eq!(wire["estimated_cost_usd"], 0.0);
        assert_eq!(wire["input_tokens"], 0);
        assert!(wire.get("reported_cost_usd").is_none());
        assert!(wire.get("output_tokens").is_none());
        wire["future_total"] = json!(1);
        assert_eq!(
            serde_json::from_value::<WorkspaceUsageTotals>(wire).unwrap(),
            totals
        );
    }
}
