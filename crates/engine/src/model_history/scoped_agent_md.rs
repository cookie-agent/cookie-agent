//! The scoped instructions actually rendered in one visible model context.
//! Do not use the log's raw digest index: an anchor, its result or the body
//! of an earlier delivery may have fallen out of this projection.

use std::collections::HashMap;

use cookie_agent_protocol::model_text::{ScopedAgentMdView, scoped_agent_md_reminder};
use cookie_agent_protocol::{
    AgentMdWorkspace, SafeDisplayText, ScopedAgentMdDelivery, ScopedAgentMdSource, Sha256Digest,
};

#[derive(Default)]
pub(super) struct VisibleScopedAgentMd<'a> {
    scopes: HashMap<(&'a AgentMdWorkspace, &'a SafeDisplayText), &'a Sha256Digest>,
    bodies: HashMap<&'a Sha256Digest, &'a ScopedAgentMdSource>,
}

impl<'a> VisibleScopedAgentMd<'a> {
    /// Renders a tool round's deliveries in event order. Only an actual
    /// full reminder makes a body eligible for later references.
    pub(super) fn reminder(
        &mut self,
        deliveries: impl IntoIterator<Item = &'a ScopedAgentMdDelivery>,
    ) -> Option<String> {
        let mut shown = Vec::new();
        for delivery in deliveries {
            let source = &delivery.source;
            let scope = (&source.workspace, &source.path);
            if self.scopes.get(&scope) == Some(&&delivery.sha256) {
                continue;
            }
            let already_visible = self.bodies.get(&delivery.sha256).copied();
            if already_visible.is_none() {
                if delivery.content.is_none() {
                    // The source is not delivered just because a reference
                    // survived. A later access can read and deliver it anew.
                    continue;
                }
                self.bodies.insert(&delivery.sha256, source);
            }
            self.scopes.insert(scope, &delivery.sha256);
            shown.push(ScopedAgentMdView {
                delivery,
                already_visible,
            });
        }
        scoped_agent_md_reminder(&shown)
    }
}
