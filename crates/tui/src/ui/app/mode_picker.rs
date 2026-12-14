//! The permission-mode picker: a click on the bottom bar's mode, `/mode`,
//! or the `/permissions` panel's mode opens it above the bar, with every
//! mode's name and one-line description
//! ([`cookie_agent_client_state::permission_modes`]), so choosing one never
//! passes through the others. An ACP agent's own modes keep cycling.

use cookie_agent_client_state::permission_modes::{FOOTNOTE, MODES};
use cookie_agent_protocol::PermissionMode;

use super::*;

/// The picker's state, in [`UxState`].
#[derive(Debug, Default)]
pub(in crate::ui) struct ModePicker {
    /// The highlighted row, by its place in [`MODES`].
    pub(in crate::ui) selected: usize,
    /// The panel the picker opened over, which it goes back to.
    back: Option<Modal>,
}

/// Each mode's name column: the longest name and a gap.
const NAME_COLUMNS: usize = 16;

impl App {
    /// Opens the picker on the mode shown now; for an ACP agent, whose
    /// harness has its own modes, cycles them instead.
    pub(in crate::ui) fn open_mode_picker(&mut self) {
        if self.agent_mode().is_some() {
            self.cycle_permission_mode();
            return;
        }
        let shown = self.displayed_permission_mode();
        self.ux.mode_picker.selected = MODES
            .iter()
            .position(|choice| choice.mode == shown)
            .unwrap_or(0);
        self.ux.mode_picker.back = (self.modal != Modal::None).then_some(self.modal);
        self.modal = Modal::PermissionModes;
    }

    fn close_mode_picker(&mut self) {
        self.modal = self.ux.mode_picker.back.take().unwrap_or(Modal::None);
    }

    /// Chooses the mode in row `index` and closes the picker.
    pub(in crate::ui) fn choose_mode_row(&mut self, index: usize) {
        let Some(choice) = MODES.get(index) else {
            return;
        };
        self.close_mode_picker();
        self.set_permission_mode(choice.mode);
    }

    pub(super) fn handle_mode_picker_key(&mut self, key: KeyEvent) {
        let last = MODES.len() - 1;
        let selected = &mut self.ux.mode_picker.selected;
        match key.code {
            KeyCode::Esc => self.close_mode_picker(),
            KeyCode::Up | KeyCode::Char('k') => *selected = selected.checked_sub(1).unwrap_or(last),
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = if *selected >= last { 0 } else { *selected + 1 };
            }
            KeyCode::Home => *selected = 0,
            KeyCode::End => *selected = last,
            KeyCode::Enter => self.choose_mode_row(self.ux.mode_picker.selected),
            // A row's number chooses it at once.
            KeyCode::Char(digit @ '1'..='9') => {
                self.choose_mode_row(usize::from(digit as u8 - b'1'));
            }
            _ => {}
        }
    }

    /// Draws the picker above the bottom bar, at its right end where the
    /// mode is.
    pub(super) fn render_mode_picker(&mut self, frame: &mut ratatui::Frame) {
        self.hit_map.ux.mode_rows.clear();
        let screen = frame.area();
        let widest = MODES
            .iter()
            .map(|choice| UnicodeWidthStr::width(choice.description))
            .max()
            .unwrap_or(0);
        // Marker, name, description, tick; a column of padding each side.
        let wanted = 2 + NAME_COLUMNS + widest + 2 + 2 + 2;
        let width = u16::try_from(wanted)
            .unwrap_or(u16::MAX)
            .min(screen.width.saturating_sub(2));
        // The rows, a blank row, the footnote, and the borders.
        let height = u16::try_from(MODES.len() + 4)
            .unwrap_or(u16::MAX)
            .min(screen.height.saturating_sub(1));
        if width < 20 || height < 4 {
            return;
        }
        let area = Rect::new(
            screen.right().saturating_sub(width + 1),
            screen.bottom().saturating_sub(height + 1),
            width,
            height,
        );
        paint_panel(frame, area, &self.theme);
        let block = crate::ui::panel_block()
            .border_style(self.theme.accent())
            .title(crate::ui::fitted_panel_title(
                "Permission mode".to_owned(),
                area.width,
            ))
            .title_bottom(
                Line::from(Span::styled(
                    " ↑↓ move · enter: choose · esc: close ",
                    self.theme.internal(),
                ))
                .right_aligned(),
            );
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let shown = self.displayed_permission_mode();
        let room = usize::from(inner.width);
        for (index, choice) in MODES.iter().enumerate() {
            let y = inner.y + u16::try_from(index).unwrap_or(u16::MAX);
            if y >= inner.bottom() {
                break;
            }
            let selected = index == self.ux.mode_picker.selected;
            let current = choice.mode == shown;
            let row_style = if selected {
                self.theme.selected()
            } else {
                Style::default()
            };
            let name_style = match (choice.mode, selected) {
                (PermissionMode::Yolo, _) => self.theme.warning(),
                (_, true) => Style::default().add_modifier(Modifier::BOLD),
                _ => Style::default(),
            };
            let tick = if current { " ✓" } else { "" };
            let description_room = room
                .saturating_sub(2 + NAME_COLUMNS + UnicodeWidthStr::width(tick) + 1)
                .max(1);
            let mut spans = vec![
                Span::raw(if selected { "› " } else { "  " }),
                Span::styled(format!("{:<NAME_COLUMNS$}", choice.name), name_style),
                Span::styled(
                    truncate_with_ellipsis(choice.description, description_room),
                    self.theme.muted_text(),
                ),
            ];
            if current {
                spans.push(Span::styled(tick, self.theme.accent()));
            }
            let row = Rect::new(inner.x, y, inner.width, 1);
            frame.render_widget(Paragraph::new(Line::from(spans)).style(row_style), row);
            self.hit_map.ux.mode_rows.push((row, index));
        }
        let footnote_y = inner.y + u16::try_from(MODES.len() + 1).unwrap_or(u16::MAX);
        if footnote_y < inner.bottom() {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    truncate_with_ellipsis(&format!("  {FOOTNOTE}"), room),
                    self.theme.muted(),
                )),
                Rect::new(inner.x, footnote_y, inner.width, 1),
            );
        }
    }
}
