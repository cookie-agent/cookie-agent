//! History format 4 to 5 (`docs/site/specs/tool-naming.md` section 6.1.1).
//!
//! Cron job IDs gained their `cron_` prefix and webhook IDs their `wh_`
//! one; nothing reads the bare eight letters and digits any more. A
//! format-4 log holds bare IDs in:
//!
//! - `job_id` members: a session cron record (`session_created.cron`), a
//!   `cache_expiry` checkpoint reason, and a planned cache compaction;
//! - `webhook_id` members: a session webhook record
//!   (`session_created.webhook`);
//! - the `source` of a producer owner whose fires or events the daemon
//!   produced, `cron:<id>` or `webhook:<id>`;
//! - the envelope `origin` of a thread prompt, `engine:cron-<id>` or
//!   `engine:webhook-<id>`.
//!
//! Each such bare ID takes its prefix. An ID already prefixed, or a value
//! of another shape, is left; nothing else in a line changes, and a line
//! without such a value is copied unchanged.

use cookie_agent_protocol::{CronJobId, WebhookId, is_bare_id_suffix};
use serde_json::Value;

use super::Step;

const CRON_ORIGIN: &str = "engine:cron-";
const WEBHOOK_ORIGIN: &str = "engine:webhook-";
const CRON_SOURCE: &str = "cron:";
const WEBHOOK_SOURCE: &str = "webhook:";

pub(super) fn convert(mut lines: Vec<Value>, _step: &mut Step<'_>) -> Result<Vec<Value>, String> {
    lines.iter_mut().for_each(prefix_line);
    Ok(lines)
}

/// `value` with `prefix` before its bare ID after `kind`, when `value` is a
/// string of `kind` and a bare ID.
fn prefixed(value: &str, kind: &str, prefix: &str) -> Option<String> {
    value
        .strip_prefix(kind)
        .filter(|id| is_bare_id_suffix(id))
        .map(|id| format!("{kind}{prefix}{id}"))
}

fn replace_with(value: &mut Value, rewrite: impl Fn(&str) -> Option<String>) {
    if let Some(new) = value.as_str().and_then(rewrite) {
        *value = Value::String(new);
    }
}

fn prefix_origin(origin: &mut Value) {
    replace_with(origin, |origin| {
        prefixed(origin, CRON_ORIGIN, CronJobId::PREFIX)
            .or_else(|| prefixed(origin, WEBHOOK_ORIGIN, WebhookId::PREFIX))
    });
}

/// Only engine fields carry these handles. In particular, a tool's result
/// and metadata may contain unrelated IDs and sources of the same shape.
fn prefix_ids(payload: &mut Value) {
    let cron_id = |id: &str| prefixed(id, "", CronJobId::PREFIX);
    match payload["type"].as_str() {
        Some("session_created") => {
            for path in ["/cron/job_id", "/cache_compaction/job_id"] {
                if let Some(job) = payload.pointer_mut(path) {
                    replace_with(job, cron_id);
                }
            }
            if let Some(webhook) = payload.pointer_mut("/webhook/webhook_id") {
                replace_with(webhook, |id| prefixed(id, "", WebhookId::PREFIX));
            }
        }
        Some("context_checkpoint_committed") if payload["reason"]["type"] == "cache_expiry" => {
            if let Some(job) = payload.pointer_mut("/reason/job_id") {
                replace_with(job, cron_id);
            }
        }
        Some("producer_message_accepted" | "producer_message_discarded")
            if payload["producer_owner"]["type"] == "external" =>
        {
            if let Some(source) = payload.pointer_mut("/producer_owner/source") {
                replace_with(source, |source| {
                    prefixed(source, CRON_SOURCE, CronJobId::PREFIX)
                        .or_else(|| prefixed(source, WEBHOOK_SOURCE, WebhookId::PREFIX))
                });
            }
        }
        _ => {}
    }
}

/// Prefixes the bare cron and webhook IDs of one line, envelope and
/// payload.
pub fn prefix_line(line: &mut Value) {
    if let Some(origin) = line.get_mut("origin") {
        prefix_origin(origin);
    }
    if let Some(payload) = line.get_mut("payload") {
        prefix_ids(payload);
    }
}
