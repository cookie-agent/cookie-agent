//! The scoped instructions actually rendered in one visible model context.
//! Do not use the log's raw digest index: an anchor, its result or the body
//! of an earlier delivery may have fallen out of this projection.

use std::collections::HashMap;

use cookie_agent_protocol::model_text::{ScopedAgentMdView, scoped_agent_md_reminder};
use oven_sdk::{HistoryTurn, InputPart};

use cookie_agent_protocol::{
    AgentMdWorkspace, SafeDisplayText, ScopedAgentMdDelivery, ScopedAgentMdSource, Sha256Digest,
};

#[derive(Default)]
pub(super) struct VisibleScopedAgentMd<'a> {
    scopes: HashMap<(&'a AgentMdWorkspace, &'a SafeDisplayText), &'a Sha256Digest>,
    bodies: HashMap<&'a Sha256Digest, &'a ScopedAgentMdSource>,
    rounds: RenderedScopedRounds,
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
            if delivery.content.is_none() && self.scopes.get(&scope) == Some(&&delivery.sha256) {
                continue;
            }
            let already_visible = if delivery.content.is_some() {
                // A full record is intentional. The tool-producing request
                // may have lost its earlier body through interception even
                // when both records survive in the durable log. Do not turn
                // this retry into a reference to an unseen earlier reminder.
                self.bodies.insert(&delivery.sha256, source);
                None
            } else if let Some(source) = self.bodies.get(&delivery.sha256) {
                Some(*source)
            } else {
                // An unresolved reference does not make its scope visible.
                continue;
            };
            self.scopes.insert(scope, &delivery.sha256);
            shown.push(ScopedAgentMdView {
                delivery,
                already_visible,
            });
        }
        let reminder = scoped_agent_md_reminder(&shown)?;
        self.rounds.0.push(RenderedScopedRound {
            reminder: Sha256Digest::of_bytes(reminder.as_bytes()),
            deliveries: shown
                .into_iter()
                .map(|view| RenderedScope {
                    workspace: view.delivery.source.workspace.clone(),
                    path: view.delivery.source.path.clone(),
                    digest: view.delivery.sha256.clone(),
                    full: view.already_visible.is_none(),
                })
                .collect(),
        });
        Some(reminder)
    }

    pub(super) fn into_rounds(self) -> RenderedScopedRounds {
        self.rounds
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct RenderedScopedRounds(Vec<RenderedScopedRound>);

#[derive(Debug, PartialEq)]
struct RenderedScopedRound {
    reminder: Sha256Digest,
    deliveries: Vec<RenderedScope>,
}

#[derive(Debug, PartialEq)]
struct RenderedScope {
    workspace: AgentMdWorkspace,
    path: SafeDisplayText,
    digest: Sha256Digest,
    full: bool,
}

#[derive(Default)]
pub(crate) struct ScopedRequestVisibility {
    scopes: HashMap<AgentMdWorkspace, HashMap<SafeDisplayText, Sha256Digest>>,
    bodies: std::collections::HashSet<Sha256Digest>,
}

impl ScopedRequestVisibility {
    pub(crate) fn contains(&self, workspace: &AgentMdWorkspace, path: &SafeDisplayText) -> bool {
        self.scopes
            .get(workspace)
            .is_some_and(|scopes| scopes.contains_key(path))
    }

    pub(crate) fn has_body(&self, digest: &Sha256Digest) -> bool {
        self.bodies.contains(digest)
    }
}

impl RenderedScopedRounds {
    /// Use the final tool-producing request, after adapter and plugin edits.
    /// A reference remains visible only behind a retained full body, in the
    /// order actually sent. Unknown or edited reminders never count.
    pub(crate) fn in_request(&self, history: &[HistoryTurn]) -> ScopedRequestVisibility {
        let mut visible = ScopedRequestVisibility::default();
        if self.0.is_empty() {
            return visible;
        }
        let rounds: HashMap<_, _> = self
            .0
            .iter()
            .map(|round| (&round.reminder, round))
            .collect();
        for turn in history {
            let HistoryTurn::User(message) = turn else {
                continue;
            };
            let [InputPart::Text(part)] = message.content.as_slice() else {
                continue;
            };
            if !part
                .text
                .starts_with("<system-reminder>\n# Scoped AGENTS.md\n")
            {
                continue;
            }
            let digest = Sha256Digest::of_bytes(part.text.as_bytes());
            let Some(round) = rounds.get(&digest) else {
                continue;
            };
            for delivery in &round.deliveries {
                if delivery.full {
                    visible.bodies.insert(delivery.digest.clone());
                }
                if visible.bodies.contains(&delivery.digest) {
                    visible
                        .scopes
                        .entry(delivery.workspace.clone())
                        .or_default()
                        .insert(delivery.path.clone(), delivery.digest.clone());
                }
            }
        }
        visible
    }
}
