//! What a model is told when it calls a tool its request does not serve:
//! why, and the step that would let the call through (AGENTS.md, tool
//! result rule 19). The causes, in the order they are checked:
//!
//! - the tool is in the session but not in this request (deferred, or it
//!   joined after the request was sent): load it or call it again;
//! - the session has it turned off (its group, or a permission rule);
//! - the machine attached to the session that offers it is down;
//! - only machines the session is not attached to offer it: ask the user
//!   to attach one, or, when `attach_machine` is offered and one of them
//!   is up, attach it;
//! - nothing the daemon knows offers it.

use cookie_agent_protocol::{RuntimeAttachment, RuntimeId, SessionId};

use super::{Engine, PublishedToolSet};
use crate::{
    deferred_tools::{TOOL_CALL, TOOL_SEARCH},
    machines_tool::ATTACH_MACHINE,
};

impl Engine {
    /// Why `tool`, which `published` does not declare, cannot be called in
    /// `session`, and what would let it through.
    pub(super) fn unpublished_tool_message(
        &self,
        session: SessionId,
        policy: &crate::policy::FrozenRunPolicy,
        tool: &str,
        published: &PublishedToolSet,
    ) -> String {
        let offered = |composition: Result<crate::runtimes::Composition, _>| {
            composition.is_ok_and(|composition| composition.get(tool).is_some())
        };
        if offered(self.compose_for_policy_with(session, policy, false)) {
            return if published.tools.contains_key(TOOL_CALL) {
                format!(
                    "`{tool}` is not declared in this request: run it through `{TOOL_CALL}` (name \"{tool}\"), after `{TOOL_SEARCH}` shows its parameters"
                )
            } else if published.tools.contains_key(TOOL_SEARCH) {
                format!(
                    "`{tool}` is not loaded: load it with `{TOOL_SEARCH}` (query \"select:{tool}\") before calling it"
                )
            } else {
                format!(
                    "`{tool}` joined this session after this step's tools were sent: call it again"
                )
            };
        }
        if offered(self.compose_session_tools(session, |_, _| true)) {
            return format!(
                "`{tool}` is turned off in this session (by its tool group or a permission rule): ask the user to turn it on if you need it"
            );
        }
        let attachments = self.session_runtimes(session).unwrap_or_default();
        let offering = self.inner.runtimes.capabilities_offering(session, tool);
        let attached = |runtime: &str, capability: &str| {
            attachments.iter().find(|attachment| {
                attachment.runtime_id.as_str() == runtime
                    && attachment.capability.as_str() == capability
            })
        };
        if let Some(attachment) = offering
            .iter()
            .find_map(|(runtime, capability, _)| attached(runtime, capability))
        {
            return self.machine_down_message(session, tool, attachment);
        }
        let label =
            |(runtime, capability, _): &(String, String, bool)| format!("`{runtime}/{capability}`");
        if !offering.is_empty() {
            let names = offering.iter().map(label).collect::<Vec<_>>().join(", ");
            let mut message = format!(
                "No machine attached to this session offers `{tool}`; {names} {} it. Ask the user to attach one",
                if offering.len() == 1 {
                    "offers"
                } else {
                    "offer"
                }
            );
            let ready = offering.iter().find(|(_, _, ready)| *ready);
            if let Some((runtime, capability, _)) =
                ready.filter(|_| published.tools.contains_key(ATTACH_MACHINE))
            {
                let workspace = self
                    .inner
                    .runtimes
                    .template_listing(runtime)
                    .and_then(|listing| {
                        listing
                            .capabilities
                            .into_iter()
                            .find(|info| info.name.as_str() == capability)
                    })
                    .is_some_and(|info| info.takes_workspace);
                message.push_str(&format!(
                    ", or attach one yourself with `{ATTACH_MACHINE}` (capability \"{runtime}/{capability}\"{})",
                    if workspace { " and a workspace" } else { "" }
                ));
            }
            message.push('.');
            return message;
        }
        let down = attachments.iter().find(|attachment| {
            attachment.runtime_id.as_str() != RuntimeId::GLOBAL
                && self
                    .inner
                    .runtimes
                    .instance(self.root_session_of(session), attachment)
                    .is_none()
        });
        if let Some(attachment) = down {
            return self.machine_down_message(session, tool, attachment);
        }
        let mut message = format!("No tool `{tool}` is offered in this session");
        if attachments
            .iter()
            .all(|attachment| attachment.runtime_id.as_str() == RuntimeId::GLOBAL)
        {
            message.push_str(
                ", which has no machine attached: tools that work on a machine's files come with one. Ask the user to attach a machine if you need it",
            );
        } else {
            message.push_str(": call only the tools this request declares");
            if published.tools.contains_key(TOOL_SEARCH) {
                message.push_str(&format!(", or find one with `{TOOL_SEARCH}`"));
            }
        }
        message.push('.');
        message
    }

    /// The message for `tool`, which `published` declares but nothing
    /// serves now: the machine it came from is down, or it left the session.
    pub(super) fn departed_tool_message(
        &self,
        session: SessionId,
        tool: &str,
        published: &PublishedToolSet,
    ) -> String {
        let source = published
            .tools
            .get(tool)
            .and_then(|published| published.source.attachment.clone());
        let attachments = self.session_runtimes(session).unwrap_or_default();
        let root = self.root_session_of(session);
        if let Some(attachment) = source
            .and_then(|name| {
                attachments
                    .iter()
                    .find(|attachment| attachment.name == name)
            })
            .filter(|attachment| self.inner.runtimes.instance(root, attachment).is_none())
        {
            return self.machine_down_message(session, tool, attachment);
        }
        super::tool_execution::tool_not_offered(tool, published.tools.contains_key(TOOL_SEARCH))
    }

    /// `tool` comes from `attachment`, which is down: what it is doing and
    /// what brings it back.
    fn machine_down_message(
        &self,
        session: SessionId,
        tool: &str,
        attachment: &RuntimeAttachment,
    ) -> String {
        let root = self.root_session_of(session);
        let per_session = self
            .inner
            .runtimes
            .is_per_session(attachment.runtime_id.as_str());
        let instance = self.runtime_instances().into_iter().find(|instance| {
            instance.runtime_id == attachment.runtime_id.as_str()
                && instance.capability == attachment.capability.as_str()
                && instance.workspace == attachment.workspace
                && instance.owner == per_session.then_some(root)
        });
        use crate::runtimes::RuntimeInstanceStatus as Status;
        let state = match instance.as_ref().map(|instance| instance.status) {
            Some(Status::Starting) => "is starting".to_owned(),
            Some(Status::Reconnecting) => "is reconnecting".to_owned(),
            Some(Status::Failed) => match instance.and_then(|instance| instance.message) {
                Some(reason) => format!("failed ({reason})"),
                None => "failed".to_owned(),
            },
            Some(Status::Ready) => "is up again".to_owned(),
            Some(Status::Stopped) | None => "is not connected".to_owned(),
        };
        format!(
            "`{tool}` comes from `{}/{}`, which this session is attached to but which {state}. Its tools return when it is back: try again later, or ask the user to reconnect it.",
            attachment.runtime_id, attachment.capability
        )
    }
}
