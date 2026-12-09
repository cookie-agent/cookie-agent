//! The held banner (`docs/site/specs/held-sessions.md`, and
//! `docs/site/specs/restart-recovery.md` section 5 for a restart): while
//! the viewed session's automatic runs are held, the conversation's last
//! row says why, with a *resume* button, above the queue strip that lists
//! what waits; Enter in an empty composer resumes too, and a message sent
//! resumes as it goes.

use super::*;

const RESUME_BUTTON: &str = " resume ";

/// The mark of a session a daemon restart interrupted: after its title in
/// the session lists, and on its held banner.
pub(in crate::ui) const INTERRUPTED_MARK: &str = "↻";

impl App {
    /// Why the viewed session is held, while it is.
    fn held_reason(
        &self,
    ) -> Option<&cookie_agent_protocol::Open<cookie_agent_protocol::HeldReason>> {
        self.store.sessions.get(&self.selected?)?.held.as_ref()
    }

    /// The banner's text while the viewed session is held: why.
    pub(in crate::ui) fn held_banner_text(&self) -> Option<String> {
        self.held_reason()
            .map(cookie_agent_client_state::queue_box::held_banner)
    }

    /// The banner row: why the session is held, what waits, and the button.
    pub(super) fn render_held_banner(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.held_resume = None;
        if area.width == 0 || area.height == 0 {
            return;
        }
        let Some(text) = self.held_banner_text() else {
            return;
        };
        // A restart's hold has its own mark, the session list's.
        let restarted = matches!(
            self.held_reason(),
            Some(cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::HeldReason::Restarted { .. }
            ))
        );
        let (mark, mark_style) = if restarted {
            (INTERRUPTED_MARK, self.theme.warning())
        } else {
            ("⏸", self.theme.assistant())
        };
        let width = usize::from(area.width);
        let button = if width >= UnicodeWidthStr::width(RESUME_BUTTON) + 12 {
            RESUME_BUTTON
        } else {
            ""
        };
        let button_width = UnicodeWidthStr::width(button);
        let text_width = width.saturating_sub(button_width + 1);
        let mark = truncate_with_ellipsis(&format!("{mark} "), text_width);
        let mark_width = UnicodeWidthStr::width(mark.as_str());
        let mut text = truncate_with_ellipsis(&text, text_width.saturating_sub(mark_width));
        text.push_str(
            &" ".repeat(
                text_width.saturating_sub(mark_width + UnicodeWidthStr::width(text.as_str())),
            ),
        );
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(mark, mark_style),
                Span::styled(text, self.theme.assistant()),
                Span::raw(" "),
                Span::styled(button, self.theme.link()),
            ]))
            .style(self.theme.panel()),
            area,
        );
        if !button.is_empty() {
            let x = area
                .x
                .saturating_add(u16::try_from(text_width + 1).unwrap_or(u16::MAX));
            let button_width = u16::try_from(button_width).unwrap_or(u16::MAX);
            self.hit_map.held_resume = Some(Rect::new(x, area.y, button_width, 1));
        }
    }

    /// Clears the viewed session's hold (`session.held.resume`).
    pub(super) fn resume_held(&mut self) {
        let Some(session_id) = self.selected else {
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let update = match client
                .resume_held_session(cookie_agent_protocol::SessionHeldResumeParams {
                    session: session_id,
                })
                .await
            {
                Ok(result) if result.resumed => return,
                Ok(_) => RpcUpdate::Notice("the session was not held".into()),
                Err(error) => RpcUpdate::failure(&error),
            };
            let _ = updates.send(update);
        });
    }
}
