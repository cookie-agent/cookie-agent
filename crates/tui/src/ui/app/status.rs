//! The status message, in the composer's bottom border: it shows for
//! [`STATUS_LIVE`], dims out over the last [`STATUS_FADE`] of it, and is
//! cleared. An error ([`App::show_error`]) shows in the error style and
//! stays until a key or click after it has been on screen for
//! [`ERROR_MIN_SHOWN`]. What stays true for a while (why a redial of
//! the daemon failed, the model catalog did not refresh) shows there too,
//! without fading, for as long as it lasts. Every message is kept, the last
//! [`STATUS_LOG_LEN`] of them, for `/messages`.

use std::time::{Duration, Instant};

use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use super::{App, truncate_with_ellipsis};

/// How long a status message shows, its fade included.
pub(super) const STATUS_LIVE: Duration = Duration::from_secs(5);
/// The end of [`STATUS_LIVE`], over which the message dims out.
const STATUS_FADE: Duration = Duration::from_secs(1);
/// The fade's steps; the 250 ms wall-clock watchdog draws each.
const FADE_STEPS: u8 = 4;
/// Between what lasts and the status message.
const SEPARATOR: &str = " · ";
/// How long an error shows before a key or click may dismiss it, so one
/// that arrives while the user types is not gone before it is seen.
const ERROR_MIN_SHOWN: Duration = Duration::from_secs(1);
/// How many status messages `/messages` keeps.
const STATUS_LOG_LEN: usize = 100;

impl App {
    /// Shows `message` as an error: in the error style, kept until the user
    /// acts, and marked in `/messages`.
    pub(in crate::ui) fn show_error(&mut self, message: impl Into<String>) {
        self.status = message.into();
        self.status_error = Some(self.status.clone());
    }

    /// Whether the status on show is an error.
    pub(in crate::ui) fn status_is_error(&self) -> bool {
        !self.status.is_empty() && self.status_error.as_deref() == Some(self.status.as_str())
    }

    /// A key or click dismisses an error that has been on screen for
    /// [`ERROR_MIN_SHOWN`]; one not drawn yet, or just drawn, stays.
    pub(in crate::ui) fn dismiss_error_status_at(&mut self, now: Instant) {
        if !self.status_is_error() {
            return;
        }
        let shown_long_enough = self.status_shown.as_ref().is_some_and(|(shown, since)| {
            *shown == self.status && now.saturating_duration_since(*since) >= ERROR_MIN_SHOWN
        });
        if shown_long_enough {
            self.status.clear();
            self.status_error = None;
            self.status_shown = None;
        }
    }

    /// Starts the clock of a new status message; the event loop calls it
    /// before each draw.
    pub(in crate::ui) fn follow_status(&mut self) {
        self.follow_status_at(Instant::now());
    }

    fn follow_status_at(&mut self, now: Instant) {
        // Once another message replaced the error, the same text set again
        // later is a notice.
        if !self.status_is_error() {
            self.status_error = None;
        }
        if self.status.is_empty() {
            self.status_shown = None;
        } else if self
            .status_shown
            .as_ref()
            .is_none_or(|(shown, _)| *shown != self.status)
        {
            self.status_shown = Some((self.status.clone(), now));
            self.log_status();
        }
    }

    fn log_status(&mut self) {
        if self.status_log.len() == STATUS_LOG_LEN {
            self.status_log.pop_front();
        }
        self.status_log
            .push_back(crate::ui::management::LoggedMessage {
                at: jiff::Zoned::now().strftime("%H:%M:%S").to_string(),
                text: self.status.clone(),
                error: self.status_is_error(),
            });
    }

    /// Clears the status message once it has shown for [`STATUS_LIVE`];
    /// whether it did.
    pub(in crate::ui) fn expire_status(&mut self) -> bool {
        self.expire_status_at(Instant::now())
    }

    pub(in crate::ui) fn expire_status_at(&mut self, now: Instant) -> bool {
        self.follow_status_at(now);
        // An error waits for the user instead of a clock.
        if self.status_is_error() {
            return false;
        }
        match &self.status_shown {
            Some((_, since)) if now.saturating_duration_since(*since) >= STATUS_LIVE => {
                self.status.clear();
                self.status_error = None;
                self.status_shown = None;
                true
            }
            _ => false,
        }
    }

    /// How far the status message has dimmed: 0 until its fade starts, then
    /// up to [`FADE_STEPS`].
    pub(super) fn status_fade(&self) -> u8 {
        self.status_fade_at(Instant::now())
    }

    pub(in crate::ui) fn status_fade_at(&self, now: Instant) -> u8 {
        let Some((shown, since)) = &self.status_shown else {
            return 0;
        };
        if *shown != self.status || self.status_is_error() {
            return 0;
        }
        let fading = now
            .saturating_duration_since(*since)
            .saturating_sub(STATUS_LIVE - STATUS_FADE);
        if fading.is_zero() {
            return 0;
        }
        let step = fading.as_millis() * u128::from(FADE_STEPS) / STATUS_FADE.as_millis() + 1;
        u8::try_from(step).map_or(FADE_STEPS, |step| step.min(FADE_STEPS))
    }

    /// What lasts while it is true, before the status message.
    fn lasting_status(&self) -> Vec<String> {
        let mut lasting = Vec::new();
        // The disconnect banner says the connection is down; here, why the
        // last try failed.
        if self.reconnecting
            && let Some(error) = &self.reconnect_error
        {
            lasting.push(format!("reconnect failed: {error}"));
        }
        if let Some(explanation) = self.runtime.durable_explanation()
            && !self.status.contains(explanation)
        {
            lasting.push(explanation.to_owned());
        }
        lasting
    }

    /// Draws the status into the bottom border of the composer at `input`,
    /// right-aligned, in what `taken` columns of attachment chips leave.
    pub(super) fn render_status(&self, frame: &mut ratatui::Frame, input: Rect, taken: u16) {
        if input.height < 2 || input.width < 8 {
            return;
        }
        // Messages not sent lead, in the error colour, while any waits on
        // the user.
        let unsent = self.unsent_count();
        let mut parts: Vec<(String, Style)> = (unsent > 0)
            .then(|| {
                let noun = if unsent == 1 { "message" } else { "messages" };
                (format!("{unsent} {noun} not sent"), self.theme.error())
            })
            .into_iter()
            .collect();
        parts.extend(
            self.lasting_status()
                .into_iter()
                .map(|part| (part, self.theme.muted())),
        );
        if !self.status.is_empty() {
            let style = if self.status_is_error() {
                self.theme.error()
            } else {
                self.theme.muted_fading(self.status_fade(), FADE_STEPS + 1)
            };
            parts.push((self.status.clone(), style));
        }
        // Two border columns each side, and a gap after the chips.
        let room =
            input
                .width
                .saturating_sub(4)
                .saturating_sub(if taken > 0 { taken + 1 } else { 0 });
        // A blank column either side of the text.
        let mut left = usize::from(room).saturating_sub(2);
        if parts.is_empty() || left < 2 {
            return;
        }
        let mut spans = vec![Span::raw(" ")];
        for (index, (text, style)) in parts.into_iter().enumerate() {
            if index > 0 {
                if left <= SEPARATOR.width() {
                    break;
                }
                spans.push(Span::styled(SEPARATOR, style));
                left -= SEPARATOR.width();
            }
            let text = truncate_with_ellipsis(&text, left);
            left = left.saturating_sub(text.width());
            spans.push(Span::styled(text, style));
        }
        spans.push(Span::raw(" "));
        let line = Line::from(spans);
        let width = u16::try_from(line.width())
            .unwrap_or(u16::MAX)
            .min(input.width);
        let x = input.right().saturating_sub(2).saturating_sub(width);
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(x, input.bottom() - 1, width, 1),
        );
    }
}
