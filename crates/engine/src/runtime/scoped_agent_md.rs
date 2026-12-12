//! The native batch's scoped-instruction barrier. Permission, fetch, and
//! delivery are separate: a sibling's fetch never grants a mutation in this
//! batch permission to act as if the model already saw the fetched scope.

use std::collections::{HashMap, HashSet};

use cookie_agent_protocol::{
    AgentMdSkipped, AgentMdWorkspace, CapabilityName, Open, PermissionAction, PermissionEffect,
    SafeDisplayText, ScopedAgentMdDelivery, ScopedAgentMdSource, SessionOrigin, ToolCallId,
    ToolSource, runtime_protocol::MAX_AGENT_MD_CANDIDATES,
};
use cookie_agent_runtime_api::{ToolError, context::AgentMdContext};

use crate::{model_history::ScopedRequestVisibility, permissions::PermissionScope};

use super::{ActiveRun, Engine, EngineError, PendingTool, PreparedToolCall, ToolFailure};

// Bound a batch's memory, log additions and round-trip amplification. An
// authorized lookup we can't finish is unresolved, not evidence of absence.
const MAX_SCOPED_BATCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_SCOPED_BATCH_PATHS: usize = 128;
const MAX_CANDIDATE_BYTES: usize = 16 * 1024;

type ScopeKey = (AgentMdWorkspace, SafeDisplayText);

#[derive(Clone, Copy)]
enum Lookup {
    Absent,
    Found,
    Unresolved,
}

#[derive(Default)]
pub(super) struct ScopedBatch {
    pub(super) deliveries: Vec<(ToolCallId, ScopedAgentMdDelivery)>,
    pub(super) skipped: Vec<(cookie_agent_protocol::AttachmentName, AgentMdSkipped)>,
    pub(super) unresolved: bool,
}

/// Only the coding instance's own file tools, not a colliding MCP/plugin tool.
pub(super) fn is_scoped_file_tool(call: &PreparedToolCall) -> bool {
    let Some(context) = &call.interception else {
        return false;
    };
    matches!(context.tool.name.as_str(), "read" | "edit" | "write")
        && matches!(&context.tool.source, Some(Open::Known(ToolSource::Runtime { capability, .. })) if *capability == CapabilityName::coding())
        && context.preparation.origin.workspace().is_some()
}

impl Engine {
    pub(super) fn scoped_agent_md_enabled(&self, active: &ActiveRun) -> Result<bool, EngineError> {
        Ok(matches!(
            self.inner.store.origin(active.session)?,
            SessionOrigin::Root
        ) && active.policy.acp_agent().is_none()
            && active
                .policy
                .registry
                .get(&active.policy.agent.agent)
                .and_then(|agent| agent.document.frontmatter.agent_md)
                .unwrap_or(self.inner.config.load().runtime.agent_md.enabled))
    }

    pub(super) async fn preflight_scoped_agent_md(
        &self,
        active: &ActiveRun,
        visible: &ScopedRequestVisibility,
        tasks: &mut [PendingTool],
    ) -> Result<ScopedBatch, EngineError> {
        let mut batch = ScopedBatch::default();
        let overlay = self
            .inner
            .store
            .get(active.session)?
            .permission_overlay
            .clone();
        let mut looked_up = HashMap::<ScopeKey, Lookup>::new();
        let mut new_bodies = HashSet::new();
        let mut files = 0;
        let mut bytes = 0;
        for task in tasks {
            if active.cancellation.is_cancelled() {
                break;
            }
            let PendingTool::Prepared { prepared: call, .. } = task else {
                continue;
            };
            if !is_scoped_file_tool(call) {
                continue;
            }
            let id = call.call.id;
            let context = call
                .interception
                .as_ref()
                .expect("scoped file tool has context");
            let mutation = context.tool.name != "read";
            let origin = &context.preparation.origin;
            let workspace_root = origin
                .workspace_root()
                .expect("scoped file tool has workspace");
            let runtime = origin.runtime().expect("scoped file tool has runtime");
            let Some(attachment) = call.attachment() else {
                continue;
            };
            let workspace = AgentMdWorkspace {
                machine: self.runtime_machine(runtime.id()).map_or_else(
                    || format!("runtime:{}", runtime.id()),
                    |name| name.to_string(),
                ),
                workspace: workspace_root.to_string_lossy().into_owned(),
            };
            let prepared = call
                .prepared
                .as_ref()
                .expect("permission resolved for prepared call");
            let cell = prepared.executor();
            let guard = cell.lock().await;
            let Some(executor) = guard.as_deref() else {
                drop(guard);
                batch.unresolved = true;
                *task = PendingTool::ImmediateFailure(unresolved());
                continue;
            };
            let paths = executor.agent_md_candidates();
            if paths.is_empty() {
                continue;
            }
            let mut context_failed = false;
            let mut new_scope = false;
            let mut selected = Vec::new();
            let grants = self.skill_grants_for_session(active.session, Some(attachment));
            let permission_scope = PermissionScope::of(origin);
            let source = |path: &SafeDisplayText| ScopedAgentMdSource {
                attachment: attachment.clone(),
                workspace: workspace.clone(),
                path: path.clone(),
            };
            let mut unique = HashSet::new();
            if paths.len() > MAX_AGENT_MD_CANDIDATES
                || paths.iter().map(|path| path.as_str().len()).sum::<usize>() > MAX_CANDIDATE_BYTES
            {
                context_failed = true;
            } else {
                for path in paths {
                    if !unique.insert(path) || source(path).validate().is_err() {
                        context_failed = true;
                        continue;
                    }
                    if permission_scope.platform == Some("windows")
                        && legacy_windows_path(path.as_str())
                    {
                        context_failed = true;
                        continue;
                    }
                    if visible.contains(&workspace, path) {
                        continue;
                    }
                    // The runtime's built-in ordinary read uses a workspace-relative
                    // policy label for a contained file. Bind it to this same origin.
                    let Ok(operation) = crate::permissions::identity::declared_operation(
                        &context.tool,
                        &origin.context_bytes(),
                        Some(&PermissionAction::READ),
                        Some(path.as_str()),
                        &serde_json::json!({"path": path}),
                    ) else {
                        context_failed = true;
                        continue;
                    };
                    let decision = self.inner.permissions.decide_operation_with_grants(
                        &active.policy.agent,
                        Some(&overlay),
                        grants.as_ref(),
                        &operation,
                        &[Some(path.to_string())],
                        permission_scope,
                    );
                    if decision.effect != PermissionEffect::Allow {
                        continue;
                    }
                    let key = (workspace.clone(), path.clone());
                    match looked_up.get(&key) {
                        Some(Lookup::Found) => new_scope = true,
                        Some(Lookup::Unresolved) => context_failed = true,
                        Some(Lookup::Absent) => {}
                        None => selected.push(path.clone()),
                    }
                }
            }
            // Count the entire selected chain before issuing its bounded fetches.
            if files + selected.len() > MAX_SCOPED_BATCH_PATHS {
                context_failed = true;
            } else {
                files += selected.len();
                for path in &selected {
                    // Fetch one file at a time. A malformed/unreadable inner
                    // file must not suppress a valid outer instruction, even
                    // though both scopes can still hold the same mutation.
                    let paths = std::slice::from_ref(path);
                    let reply = tokio::select! {
                        reply = executor.fetch_agent_md(paths) => reply.and_then(|reply| checked_reply(reply, paths)),
                        () = active.cancellation.cancelled() => break,
                    };
                    let Ok((mut entries, mut skipped)) = reply else {
                        context_failed = true;
                        looked_up.insert((workspace.clone(), path.clone()), Lookup::Unresolved);
                        continue;
                    };
                    let outcome = if let Some(skip) = skipped.remove(path) {
                        batch.skipped.push((attachment.clone(), skip));
                        context_failed = true;
                        Lookup::Unresolved
                    } else if let Some(entry) = entries.remove(path) {
                        let Ok(mut delivery) =
                            ScopedAgentMdDelivery::full(source(path), entry.content)
                        else {
                            context_failed = true;
                            looked_up.insert((workspace.clone(), path.clone()), Lookup::Unresolved);
                            continue;
                        };
                        let known = visible.has_body(&delivery.sha256)
                            || new_bodies.contains(&delivery.sha256);
                        let charge = delivery.content.as_ref().map_or(0, String::len);
                        if !known && charge > MAX_SCOPED_BATCH_BYTES.saturating_sub(bytes) {
                            context_failed = true;
                            Lookup::Unresolved
                        } else {
                            if known {
                                delivery.content = None;
                            } else {
                                bytes += charge;
                                new_bodies.insert(delivery.sha256.clone());
                            }
                            batch.deliveries.push((id, delivery));
                            new_scope = true;
                            Lookup::Found
                        }
                    } else {
                        Lookup::Absent
                    };
                    looked_up.insert((workspace.clone(), path.clone()), outcome);
                }
            }
            drop(guard);
            batch.unresolved |= context_failed;
            if context_failed && mutation {
                *task = PendingTool::ImmediateFailure(unresolved());
            } else if new_scope && mutation {
                *task = PendingTool::ImmediateFailure(ToolError::execution(
                    "The path was not changed. Review the applicable scoped AGENTS.md instructions after the tool results, reconsider the change, and retry with a new call if appropriate.",
                ).into());
            }
        }
        Ok(batch)
    }
}

fn unresolved() -> ToolFailure {
    ToolError::execution("The path was not changed: applicable scoped AGENTS.md instructions could not be resolved. Resolve the instruction lookup before retrying.").into()
}

fn legacy_windows_path(path: &str) -> bool {
    let mut parts = path.split('/');
    parts
        .next()
        .is_some_and(|part| part.eq_ignore_ascii_case(".cookie-agent"))
        && parts
            .next()
            .is_some_and(|part| part.eq_ignore_ascii_case("agents"))
}

/// A runtime's scoped instruction reply, checked: the entries it read and
/// the ones it skipped, each keyed by the path asked for.
type CheckedReply = (
    HashMap<SafeDisplayText, cookie_agent_protocol::AgentMdEntry>,
    HashMap<SafeDisplayText, AgentMdSkipped>,
);

fn checked_reply(
    reply: AgentMdContext,
    selected: &[SafeDisplayText],
) -> Result<CheckedReply, ToolError> {
    let invalid = || ToolError::execution("runtime returned invalid scoped instruction results");
    let mut entries = HashMap::new();
    let mut skipped = HashMap::new();
    for entry in reply.entries {
        if !selected.contains(&entry.source)
            || entry.validate().is_err()
            || entries.insert(entry.source.clone(), entry).is_some()
        {
            return Err(invalid());
        }
    }
    for skip in reply.skipped {
        if !selected.contains(&skip.path)
            || skip.validate().is_err()
            || entries.contains_key(&skip.path)
            || skipped.insert(skip.path.clone(), skip).is_some()
        {
            return Err(invalid());
        }
    }
    Ok((entries, skipped))
}
