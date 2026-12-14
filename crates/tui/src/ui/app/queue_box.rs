//! The queue box (`docs/site/specs/restart-recovery.md` section 5): the
//! strip above the composer that lists what waits for the selected
//! session's model, drawn from its `SessionMeta::queue`, the panel its
//! `+N more` (or `/queue`) opens on the whole list, and the actions of a
//! row: the user's message goes back into the composer, a producer's
//! message opens whole, and the restart notice can be dismissed.

use cookie_agent_client_state::queue_box::{
    QueueRow, QueueRowAction, VISIBLE_QUEUE_ROWS, queue_rows, visible_rows,
};
use cookie_agent_protocol::{
    ProducerMessageId, QueueItem, QueueItemKind, SessionQueueDismissParams,
};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use super::{
    App, Modal, QueueControl, QueueControlHit, QueueEntryHit, RpcUpdate, ellipsize_single_line,
    paint_panel, truncate_with_ellipsis,
};

/// What a message queued behind the running run says it waits for.
const QUEUED_NOTE: &str = "waits for the current turn";

/// A row's control that dismisses the restart notice.
const DISMISS: &str = " dismiss ";
const SEND_NOW: &str = " send now ";

/// A row's control and its label: the restart notice's *dismiss*, or
/// *send now* on a message of the user's queued behind the run.
fn row_control(row: &QueueRow) -> Option<(&'static str, QueueControl)> {
    if row.dismiss {
        return row
            .item
            .message
            .map(|message| (DISMISS, QueueControl::Dismiss(message)));
    }
    match row.action {
        QueueRowAction::TakeBack(seq)
            if row.item.mode == cookie_agent_protocol::InputDelivery::Queue =>
        {
            Some((SEND_NOW, QueueControl::SendNow(seq)))
        }
        _ => None,
    }
}

#[derive(Debug, Default)]
pub(super) struct QueuePanelState {
    /// The highlighted row, by its place in the queue.
    pub(super) selected: usize,
}

impl App {
    /// The rows of what waits for the selected session's model, in the
    /// order the model gets it, from its metadata's live `queue`.
    pub(in crate::ui) fn selected_queue_rows(&self) -> Vec<QueueRow> {
        let Some(meta) = self.selected_session_meta() else {
            return Vec::new();
        };
        let origin = self.client.origin();
        let mut rows = queue_rows(&meta.queue, origin.as_ref());
        // The user's message is this client's when its origin is this
        // connection's, as the composer's restore decides: before the
        // daemon names this connection, the messages it names no one for.
        for row in &mut rows {
            row.own = row.item.kind == QueueItemKind::User && row.item.origin == origin;
        }
        rows
    }

    /// The seq of this client's newest message it can take back: what Up
    /// in an empty composer recalls.
    pub(in crate::ui) fn newest_own_input_seq(&self) -> Option<u64> {
        self.selected_queue_rows()
            .into_iter()
            .filter(|row| row.own)
            .filter_map(|row| match row.action {
                QueueRowAction::TakeBack(seq) => Some(seq),
                _ => None,
            })
            .max()
    }

    /// Strip height in rows: zero while nothing waits, so the layout
    /// leaves no stray border behind; else the rows `visible_rows` shows
    /// (the `+N more` fold among them) and the borders.
    pub(in crate::ui) fn queue_strip_height(&self) -> u16 {
        let count = self.selected_queue_rows().len();
        if count == 0 {
            return 0;
        }
        let (shown, folded) = visible_rows(count);
        u16::try_from(shown + usize::from(folded > 0))
            .unwrap_or(u16::MAX)
            .saturating_add(2)
    }

    /// The strip's labels that change with the clock alone: each delayed
    /// run's countdown, so the strip redraws when one of them changes.
    /// What waits says what for, never for how long.
    pub(in crate::ui) fn queue_clock_label(&self) -> Option<String> {
        let rows = self.selected_queue_rows();
        if rows.is_empty() {
            return None;
        }
        let now = jiff::Timestamp::now();
        let mut label = String::new();
        for row in &rows {
            label.push_str(&delay_suffix(&row.item, now));
        }
        Some(label)
    }

    /// The text after a row's title: who sent another client's message,
    /// and when a delayed run starts.
    fn queue_row_suffix(&self, row: &QueueRow, now: jiff::Timestamp) -> String {
        let author = if row.item.kind == QueueItemKind::User && !row.own {
            self.input_author(row.item.origin.as_ref())
                .map(|author| format!(" · {author}"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        format!("{author}{}", delay_suffix(&row.item, now))
    }

    /// One row's line, `width` cells wide: its mark, its text cut to fit,
    /// and what follows it.
    fn queue_row_line(
        &self,
        row: &QueueRow,
        width: usize,
        now: jiff::Timestamp,
        style: Style,
    ) -> Line<'static> {
        // Marks take two cells, wide or not, so the rows' text lines up.
        let pad = " ".repeat(2usize.saturating_sub(UnicodeWidthStr::width(row.glyph)));
        let prefix = truncate_with_ellipsis(&format!("{}{pad} ", row.glyph), width);
        let suffix = self.queue_row_suffix(row, now);
        let available = width
            .saturating_sub(UnicodeWidthStr::width(prefix.as_str()))
            .saturating_sub(UnicodeWidthStr::width(suffix.as_str()));
        let text = if available == 0 {
            String::new()
        } else {
            ellipsize_single_line(&row.text, available)
        };
        let mut line = format!("{prefix}{text}{suffix}");
        line = truncate_with_ellipsis(&line, width);
        let used = UnicodeWidthStr::width(line.as_str());
        // A message queued behind the run says what it waits for, at the
        // right end, where the row has room for it.
        let note = (row.item.kind == QueueItemKind::User
            && row.item.mode == cookie_agent_protocol::InputDelivery::Queue)
            .then_some(QUEUED_NOTE)
            .filter(|note| used + 2 + UnicodeWidthStr::width(*note) < width);
        let note_width = note.map_or(0, |note| UnicodeWidthStr::width(note) + 1);
        line.push_str(&" ".repeat(width.saturating_sub(used + note_width)));
        let mut spans = vec![Span::styled(line, style)];
        if let Some(note) = note {
            spans.push(Span::styled(note, self.theme.faint()));
            spans.push(Span::styled(" ", style));
        }
        Line::from(spans)
    }

    /// Render the strip between the conversation pane and the status line.
    pub(in crate::ui) fn render_queue_strip(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.queue_entries.clear();
        self.hit_map.queue_controls.clear();
        self.hit_map.queue_more = None;
        if area.height == 0 || area.width < 3 {
            return;
        }
        let rows = self.selected_queue_rows();
        if rows.is_empty() {
            return;
        }
        // An ACP agent without the steering extension takes steered input
        // only with its next turn.
        let unsteerable = self
            .selected
            .and_then(|id| self.store.sessions.get(&id))
            .and_then(|state| state.acp.steers_into_turn(state.run_agent.as_ref()))
            == Some(false);
        let title = truncate_with_ellipsis(
            &format!(
                "Pending{}",
                if unsteerable {
                    " · queued: this agent can't be steered"
                } else {
                    ""
                }
            ),
            usize::from(
                area.width
                    .saturating_sub(2 + 2 * crate::ui::PANEL_TITLE_PAD),
            ),
        );
        let block = crate::ui::panel_block()
            .title(crate::ui::panel_title(Span::styled(
                title,
                self.theme.muted(),
            )))
            .border_style(self.theme.panel_border())
            .style(self.theme.panel());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let budget = usize::from(inner.height);
        if budget == 0 || inner.width == 0 {
            return;
        }
        let shown = fitted_rows(rows.len(), budget);
        let folded = rows.len() - shown;
        let width = usize::from(inner.width);
        let now = jiff::Timestamp::now();
        let mut lines = Vec::new();
        for (index, row) in rows.iter().enumerate().take(shown) {
            let y = inner
                .y
                .saturating_add(u16::try_from(index).unwrap_or(u16::MAX));
            let control =
                row_control(row).filter(|(label, _)| width > UnicodeWidthStr::width(*label) + 8);
            let control_width = control.map_or(0, |(label, _)| UnicodeWidthStr::width(label));
            let row_width = width - control_width;
            let mut line = self.queue_row_line(row, row_width, now, self.theme.muted());
            if let Some((label, control)) = control {
                line.spans
                    .push(Span::styled(label.to_owned(), self.theme.link()));
                self.hit_map.queue_controls.push(QueueControlHit {
                    rect: Rect::new(
                        inner.x.saturating_add(row_width as u16),
                        y,
                        control_width as u16,
                        1,
                    ),
                    index,
                    control,
                });
            }
            lines.push(line);
            if row.action != QueueRowAction::None {
                self.hit_map.queue_entries.push(QueueEntryHit {
                    rect: Rect::new(inner.x, y, row_width as u16, 1),
                    index,
                    action: row.action,
                });
            }
        }
        if folded > 0 {
            lines.push(Line::from(Span::styled(
                truncate_with_ellipsis(&format!("+{folded} more"), width),
                self.theme.muted(),
            )));
            self.hit_map.queue_more = Some(Rect::new(
                inner.x,
                inner
                    .y
                    .saturating_add(u16::try_from(shown).unwrap_or(u16::MAX)),
                inner.width,
                1,
            ));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }

    /// What a click or Enter on a row does: the user's message goes back
    /// into the composer, a producer's message opens whole.
    pub(super) fn activate_queue_action(&mut self, action: QueueRowAction) {
        match action {
            QueueRowAction::TakeBack(seq) => self.recall_input(seq),
            QueueRowAction::Open(message) => self.open_queue_item(message),
            QueueRowAction::None => {}
        }
    }

    /// Opens the waiting message `message` whole in the read-only detail
    /// panel, which reads it (`session.queue.read`).
    pub(super) fn open_queue_item(&mut self, message: ProducerMessageId) {
        let Some(session_id) = self.selected else {
            return;
        };
        let title = self
            .selected_queue_rows()
            .into_iter()
            .find(|row| row.item.message == Some(message))
            .map(|row| format!("{} {}", row.glyph, row.text))
            .unwrap_or_default();
        self.open_queued_detail(session_id, message, title);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .read_queue_item(cookie_agent_protocol::SessionQueueReadParams {
                    session: session_id,
                    message,
                })
                .await
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::QueueItemRead {
                session_id,
                message,
                result,
            });
        });
    }

    /// What a row's control does: dismisses the restart notice, or sends a
    /// queued message now.
    pub(super) fn activate_queue_control(&mut self, control: QueueControl) {
        match control {
            QueueControl::Dismiss(message) => self.dismiss_queue_item(message),
            QueueControl::SendNow(seq) => self.send_queued_now(seq),
        }
    }

    /// *Send now*: takes the user's queued message `seq` back
    /// (`session.recall_input`) and sends it again as a steer, which goes
    /// in at the running run's next step, as the web's does.
    pub(super) fn send_queued_now(&mut self, seq: u64) {
        let Some(session_id) = self.selected else {
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let update = match client
                .recall_input(cookie_agent_protocol::SessionRecallInputParams {
                    session: session_id,
                    seq,
                })
                .await
            {
                Ok(cookie_agent_protocol::SessionRecallInputResult::Recalled { content }) => {
                    RpcUpdate::SendNowRecalled {
                        session_id,
                        content,
                    }
                }
                Ok(cookie_agent_protocol::SessionRecallInputResult::Gone) => {
                    RpcUpdate::Notice("that message is no longer waiting".to_owned())
                }
                Err(error) => RpcUpdate::failure(&error),
            };
            let _ = updates.send(update);
        });
    }

    /// The queued message *send now* took back goes out again as a steer,
    /// to its own session whichever one is on screen.
    pub(super) fn send_recalled_now(
        &mut self,
        session_id: cookie_agent_protocol::SessionId,
        content: cookie_agent_protocol::UserContent,
    ) {
        let input = crate::state::ComposerInput::of(&content);
        // Should the run have ended meanwhile, the steer starts one with
        // the composer's selection when it shows this session.
        let selection = (self.selected == Some(session_id))
            .then(|| self.validated_draft_selection())
            .flatten();
        self.send_through_outbox(
            cookie_agent_client_state::outbox::Message {
                key: super::client_run_id(),
                session: Some(session_id),
                content,
                input,
                mode: cookie_agent_protocol::InputDelivery::Steer,
                selection,
                reset_fallback: false,
            },
            None,
        );
        self.status = "sending the queued message now".into();
    }

    /// Dismisses the restart notice `message` (`session.queue.dismiss`).
    /// The queue's next update takes its row away.
    pub(super) fn dismiss_queue_item(&mut self, message: ProducerMessageId) {
        let Some(session_id) = self.selected else {
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let update = match client
                .dismiss_queue_item(SessionQueueDismissParams {
                    session: session_id,
                    message,
                })
                .await
            {
                Ok(result) if result.dismissed => {
                    RpcUpdate::Notice("restart notice dismissed".into())
                }
                Ok(_) => RpcUpdate::Notice("the restart notice was already sent".into()),
                Err(error) => RpcUpdate::failure(&error),
            };
            let _ = updates.send(update);
        });
    }

    /// Opens the panel on everything that waits (`+N more`, `/queue`).
    pub(in crate::ui) fn open_queue_panel(&mut self) {
        if self.selected_queue_rows().is_empty() {
            self.status = "nothing waits for this session's model".into();
            return;
        }
        self.queue_panel = QueuePanelState::default();
        self.modal = Modal::Queue;
    }

    pub(super) fn render_queue_panel(&mut self, frame: &mut ratatui::Frame) {
        self.hit_map.queue_panel_rows.clear();
        self.hit_map.queue_panel_controls.clear();
        let rows = self.selected_queue_rows();
        if rows.is_empty() {
            self.modal = Modal::None;
            return;
        }
        self.queue_panel.selected = self.queue_panel.selected.min(rows.len() - 1);
        let frame_area = frame.area();
        if frame_area.width < 12 || frame_area.height < 4 {
            return;
        }
        let width = frame_area.width.min(90);
        let height = frame_area.height.min(
            u16::try_from(rows.len())
                .unwrap_or(u16::MAX)
                .saturating_add(2),
        );
        let area = Rect::new(
            frame_area.x + (frame_area.width - width) / 2,
            frame_area.y + (frame_area.height - height) / 2,
            width,
            height,
        );
        paint_panel(frame, area, &self.theme);
        let inner_width = usize::from(area.width.saturating_sub(2));
        let visible = usize::from(area.height.saturating_sub(2));
        // The highlighted row stays in view.
        let start = (self.queue_panel.selected + 1).saturating_sub(visible);
        let now = jiff::Timestamp::now();
        let mut lines = Vec::new();
        for (line, (index, row)) in rows
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            let y = area.y + 1 + u16::try_from(line).unwrap_or(u16::MAX);
            let control = row_control(row)
                .filter(|(label, _)| inner_width > UnicodeWidthStr::width(*label) + 8);
            let control_width = control.map_or(0, |(label, _)| UnicodeWidthStr::width(label));
            let row_width = inner_width - control_width;
            let style = if index == self.queue_panel.selected {
                self.theme.selected()
            } else {
                self.theme.body()
            };
            let mut rendered = self.queue_row_line(row, row_width, now, style);
            if let Some((label, control)) = control {
                rendered
                    .spans
                    .push(Span::styled(label.to_owned(), self.theme.link()));
                self.hit_map.queue_panel_controls.push(QueueControlHit {
                    rect: Rect::new(area.x + 1 + row_width as u16, y, control_width as u16, 1),
                    index,
                    control,
                });
            }
            if row.action != QueueRowAction::None {
                self.hit_map.queue_panel_rows.push(QueueEntryHit {
                    rect: Rect::new(area.x + 1, y, row_width as u16, 1),
                    index,
                    action: row.action,
                });
            }
            lines.push(rendered);
        }
        frame.render_widget(
            Paragraph::new(lines).block(
                crate::ui::panel_block()
                    .border_style(self.theme.panel_border())
                    .title(crate::ui::panel_title(Span::styled(
                        truncate_with_ellipsis(&format!("Pending ({})", rows.len()), inner_width),
                        self.theme.heading(),
                    )))
                    .title_bottom(crate::ui::panel_title(
                        Line::from(Span::styled(
                            truncate_with_ellipsis(
                                "Up/Down · Enter: open or take back · s: send now · d: dismiss · Esc: close",
                                inner_width,
                            ),
                            self.theme.internal(),
                        ))
                        .right_aligned(),
                    )),
            ),
            area,
        );
    }

    pub(super) fn handle_queue_panel_key(&mut self, key: KeyEvent) {
        let rows = self.selected_queue_rows();
        match key.code {
            KeyCode::Esc => self.modal = Modal::None,
            KeyCode::Up => {
                self.queue_panel.selected = self.queue_panel.selected.saturating_sub(1);
            }
            KeyCode::Down if !rows.is_empty() => {
                self.queue_panel.selected = (self.queue_panel.selected + 1).min(rows.len() - 1);
            }
            KeyCode::Enter => match rows.get(self.queue_panel.selected) {
                Some(row) => self.activate_queue_panel_row(row.action),
                None => self.modal = Modal::None,
            },
            KeyCode::Char('s') => match rows.get(self.queue_panel.selected).and_then(row_control) {
                Some((_, control @ QueueControl::SendNow(_))) => {
                    self.activate_queue_control(control);
                }
                _ => self.status = "only a message queued behind the run can be sent now".into(),
            },
            KeyCode::Char('d') | KeyCode::Delete => match rows.get(self.queue_panel.selected) {
                Some(row) if row.dismiss => {
                    if let Some(message) = row.item.message {
                        self.dismiss_queue_item(message);
                    }
                }
                Some(_) => self.status = "only the restart notice can be dismissed".into(),
                None => {}
            },
            _ => {}
        }
    }

    /// A panel row's action: taking a message back closes the panel, so
    /// the composer it went to shows; opening one shows it in its place.
    pub(super) fn activate_queue_panel_row(&mut self, action: QueueRowAction) {
        match action {
            QueueRowAction::TakeBack(_) => {
                self.modal = Modal::None;
                self.activate_queue_action(action);
            }
            QueueRowAction::Open(_) => self.activate_queue_action(action),
            QueueRowAction::None => {
                self.status = "this message waits for the next run and can't be taken back".into();
            }
        }
    }
}

/// How many of `count` rows a strip of `budget` rows shows, leaving one
/// for `+N more` when they do not all fit: `visible_rows`, in a strip that
/// has the room for it.
fn fitted_rows(count: usize, budget: usize) -> usize {
    if budget >= VISIBLE_QUEUE_ROWS {
        return visible_rows(count).0;
    }
    if count > budget {
        budget.saturating_sub(1)
    } else {
        count
    }
}

/// ` · starts in 2m` while a retry's backoff delays the run that takes
/// `item`; nothing otherwise.
fn delay_suffix(item: &QueueItem, now: jiff::Timestamp) -> String {
    let Some(until) = item.delayed_until else {
        return String::new();
    };
    let seconds = until.duration_since(now).as_secs();
    if seconds <= 0 {
        return " · starting".to_owned();
    }
    format!(" · starts in {}", delay_label(seconds))
}

/// A countdown: seconds under a minute, then minutes, then hours.
fn delay_label(seconds: i64) -> String {
    match seconds {
        ..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", (seconds + 59) / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_strip_leaves_a_row_for_the_fold() {
        // One row: only the fold.
        assert_eq!(fitted_rows(2, 1), 0);
        assert_eq!(fitted_rows(1, 1), 1);
        assert_eq!(fitted_rows(3, 2), 1);
        assert_eq!(fitted_rows(5, VISIBLE_QUEUE_ROWS), visible_rows(5).0);
        assert_eq!(fitted_rows(2, VISIBLE_QUEUE_ROWS), 2);
    }

    #[test]
    fn the_delay_counts_down_in_coarser_units() {
        assert_eq!(delay_label(59), "59s");
        assert_eq!(delay_label(60), "1m");
        assert_eq!(delay_label(61), "2m");
        assert_eq!(delay_label(3600), "1h");
    }
}
