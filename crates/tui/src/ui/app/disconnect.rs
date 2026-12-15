//! While the connection to the daemon is down and the TUI redials it: a
//! banner on the conversation's top row says so, with how many tries and
//! how long, and a *Retry now* button that redials without waiting out the
//! delay; the conversation under it is dimmed, since it may be out of
//! date, and the bar says *disconnected*. A session whose resume failed
//! says so in its composer, with a *Retry* button.

use std::sync::Arc;
use std::time::Instant;

use super::*;

const RETRY_BUTTON: &str = " Retry now ";

/// The composer's button that asks the daemon again to resume a session.
const RESUME_RETRY_BUTTON: &str = " Retry ";

/// What the bar says in place of where the session works while the
/// connection is down.
pub(in crate::ui) const DISCONNECTED: &str = "disconnected";

/// The redial's progress, for the banner.
#[derive(Default)]
pub(in crate::ui) struct ReconnectView {
    /// When the connection dropped.
    pub(in crate::ui) since: Option<Instant>,
    /// The redials that failed so far.
    pub(in crate::ui) failures: u32,
    /// Wakes the redial loop from its delay: *Retry now*.
    pub(in crate::ui) retry: Arc<tokio::sync::Notify>,
}

impl App {
    /// Notes the start of a redial, for the banner.
    pub(in crate::ui) fn note_reconnect_started(&mut self) {
        self.ux.reconnect.since = Some(Instant::now());
        self.ux.reconnect.failures = 0;
    }

    /// One redial failed.
    pub(super) fn note_reconnect_failed(&mut self) {
        self.ux.reconnect.failures = self.ux.reconnect.failures.saturating_add(1);
    }

    /// *Retry now*: the redial loop stops waiting and dials.
    pub(in crate::ui) fn retry_reconnect_now(&mut self) {
        if self.reconnecting {
            self.ux.reconnect.retry.notify_one();
            self.status = "Retrying the connection…".into();
        }
    }

    /// The banner's text, while the TUI redials: what is going on, then
    /// the try and how long it has been down.
    pub(in crate::ui) fn reconnect_banner_text(&self) -> Option<(String, String)> {
        if !self.reconnecting {
            return None;
        }
        let starting = self
            .restart
            .status
            .as_ref()
            .is_some_and(cookie_agent_client_state::daemon_status::is_starting);
        let heading = if starting {
            "daemon starting — waiting until it is ready…"
        } else {
            "daemon disconnected — reconnecting…"
        };
        let attempt = self.ux.reconnect.failures.saturating_add(1);
        let down = self.ux.reconnect.since.map_or_else(String::new, |since| {
            format!(
                " · {}",
                cookie_agent_client_state::format::format_elapsed(since.elapsed())
            )
        });
        Some((
            heading.to_owned(),
            format!(" attempt {attempt}{down} · the conversation below may be out of date"),
        ))
    }

    /// The banner row: the mark, what is going on, the try and how long,
    /// and the button.
    pub(super) fn render_reconnect_banner(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.ux.reconnect_retry = None;
        if area.width == 0 || area.height == 0 {
            return;
        }
        let Some((heading, detail)) = self.reconnect_banner_text() else {
            return;
        };
        let width = usize::from(area.width);
        let button = if width >= UnicodeWidthStr::width(RETRY_BUTTON) + 12 {
            RETRY_BUTTON
        } else {
            ""
        };
        let button_width = UnicodeWidthStr::width(button);
        let text_width = width.saturating_sub(button_width + 1);
        let mark = truncate_with_ellipsis("⟳ ", text_width);
        let mut left = text_width.saturating_sub(UnicodeWidthStr::width(mark.as_str()));
        let heading = truncate_with_ellipsis(&heading, left);
        left = left.saturating_sub(UnicodeWidthStr::width(heading.as_str()));
        let mut detail = truncate_with_ellipsis(&detail, left);
        left = left.saturating_sub(UnicodeWidthStr::width(detail.as_str()));
        detail.push_str(&" ".repeat(left));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(mark, self.theme.warning()),
                Span::styled(heading, self.theme.assistant().add_modifier(Modifier::BOLD)),
                Span::styled(detail, self.theme.muted()),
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
            self.hit_map.ux.reconnect_retry = Some(Rect::new(x, area.y, button_width, 1));
        }
    }

    /// The session whose resume failed, when it is the one shown: its
    /// composer offers a retry.
    pub(super) fn resume_failed(&self) -> Option<SessionId> {
        self.selected.filter(|session| {
            self.new_session_draft.is_none()
                && matches!(
                    self.read_only_sessions.get(session),
                    Some(ReadOnly::Failed(_))
                )
        })
    }

    /// The composer's *Retry* at the end of its first row, over the
    /// placeholder that says resuming failed.
    pub(super) fn render_resume_retry(&mut self, frame: &mut ratatui::Frame, text: Rect) {
        self.hit_map.ux.resume_retry = None;
        if self.resume_failed().is_none() || !self.input.as_str().is_empty() {
            return;
        }
        let button_width =
            u16::try_from(UnicodeWidthStr::width(RESUME_RETRY_BUTTON)).unwrap_or(u16::MAX);
        // Room for the button and a few cells of the reason beside it.
        if text.height == 0 || text.width < button_width.saturating_add(12) {
            return;
        }
        let rect = Rect::new(text.x + text.width - button_width, text.y, button_width, 1);
        // A blank cell before it, over the end of a long reason.
        let gap = Rect::new(rect.x - 1, text.y, 1, 1);
        frame.render_widget(Paragraph::new(" "), gap);
        frame.render_widget(
            Paragraph::new(Span::styled(RESUME_RETRY_BUTTON, self.theme.link())),
            rect,
        );
        self.hit_map.ux.resume_retry = Some(rect);
    }

    /// Dims what the conversation pane drew: it may be out of date.
    pub(super) fn dim_while_disconnected(&self, frame: &mut ratatui::Frame, area: Rect) {
        if self.reconnecting {
            frame
                .buffer_mut()
                .set_style(area, Style::default().add_modifier(Modifier::DIM));
        }
    }
}
