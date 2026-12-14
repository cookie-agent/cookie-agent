//! The viewed conversation's pending messages, after its last row
//! (`docs/site/specs/send-feedback.md`): each a dimmed *You* block whose
//! last line says where it is, with retry and edit once it was not sent.

use cookie_agent_client_state::outbox::{Phase, stage_label};
use ratatui::text::{Line, Span};

use super::*;
use crate::ui::app::{OutgoingAction, OutgoingSpot};

impl App {
    /// The viewed conversation's pending messages, drawn after its last
    /// row, and where their actions sit.
    pub(super) fn outgoing_lines(
        &self,
        width: u16,
        lines: &mut Vec<Line<'static>>,
        spots: &mut Vec<OutgoingSpot>,
    ) {
        let viewed = self.viewed_session();
        let now = jiff::Timestamp::now();
        for (index, entry) in self.store.outbox.entries().iter().enumerate() {
            if entry.session != viewed {
                continue;
            }
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            let phase = entry.phase(now);
            let unsent = phase.unsent();
            let style = if unsent {
                self.theme.user()
            } else {
                self.theme.muted()
            };
            let body = entry
                .text()
                .lines()
                .map(|line| Line::styled(line.to_owned(), style))
                .collect::<Vec<_>>();
            let block = role_block(Role::User, body, width, &self.theme);
            lines.extend(block.into_iter().map(|line| {
                if unsent {
                    line
                } else {
                    Line::from(
                        line.spans
                            .into_iter()
                            .map(|span| Span::styled(span.content, style))
                            .collect::<Vec<_>>(),
                    )
                }
            }));
            let mut spans = vec![Span::styled("└─ ", style)];
            let action = |label: &'static str| Span::styled(label, self.theme.accent());
            let mut actions = Vec::new();
            match &phase {
                Phase::Creating { elapsed } => spans.push(Span::styled(
                    format!("⇡ creating session… {}", seconds(*elapsed)),
                    style,
                )),
                Phase::Sending { elapsed } | Phase::Waiting { elapsed } => spans.push(
                    Span::styled(format!("⇡ sending… {}", seconds(*elapsed)), style),
                ),
                Phase::Slow { elapsed } => {
                    spans.push(Span::styled(
                        format!("⇡ daemon slow — still waiting {}", seconds(*elapsed)),
                        self.theme.warning(),
                    ));
                    spans.push(Span::styled(" · esc to take back", style));
                }
                Phase::Preparing { stage, elapsed } => spans.push(Span::styled(
                    format!("⇡ {}… {}", stage_label(stage), seconds(*elapsed)),
                    style,
                )),
                Phase::Offline => {
                    spans.push(Span::styled(
                        "⇡ not connected — sends when the daemon is back",
                        self.theme.warning(),
                    ));
                    spans.push(Span::styled(" · ", style));
                    actions.push((spans.len(), OutgoingAction::Edit));
                    spans.push(action("e edit"));
                }
                Phase::Failed { reason } => {
                    spans.push(Span::styled("✗ not sent", self.theme.error()));
                    spans.push(Span::styled(format!(" — {reason} · "), self.theme.muted()));
                    actions.push((spans.len(), OutgoingAction::Retry));
                    spans.push(action("r retry"));
                    spans.push(Span::styled(" · ", self.theme.muted()));
                    actions.push((spans.len(), OutgoingAction::Edit));
                    spans.push(action("e edit"));
                }
            }
            let line = lines.len();
            for (at, action) in actions {
                let x = spans[..at].iter().map(Span::width).sum::<usize>();
                let span_width = spans[at].width();
                if x + span_width <= usize::from(width) {
                    spots.push(OutgoingSpot {
                        line,
                        x: u16::try_from(x).unwrap_or(u16::MAX),
                        width: u16::try_from(span_width).unwrap_or(u16::MAX),
                        index,
                        action,
                    });
                }
            }
            lines.push(Line::from(spans));
        }
    }
}

/// Whole seconds, as the state line counts them.
fn seconds(elapsed: std::time::Duration) -> String {
    format!("{}s", elapsed.as_secs())
}
