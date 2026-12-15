//! `/keys` (also `help`, or `?` in an empty composer): the key reference,
//! drawn from [`crate::ui::keymap`], and the small client-side state the UX
//! review's additions keep on [`App`].

use super::*;

use crate::ui::keymap::{KeySection, section_bindings};

/// State the UX review's additions keep on [`App`], boxed there: an `App`
/// lives on the stack in tests, near its limit.
#[derive(Default)]
pub(in crate::ui) struct UxState {
    /// Palette commands chosen this run, newest first, which an empty
    /// palette search lists first.
    pub(in crate::ui) recent_commands: Vec<&'static str>,
    /// The `/keys` overlay's filter.
    pub(in crate::ui) keys_filter: InputState,
    /// How far the `/keys` overlay is scrolled, in rows.
    pub(in crate::ui) keys_scroll: u16,
    /// The permission-mode picker.
    pub(in crate::ui) mode_picker: super::mode_picker::ModePicker,
    /// The start screen's highlighted row.
    pub(in crate::ui) start_selected: usize,
    /// The redial's progress while the connection is down.
    pub(in crate::ui) reconnect: super::disconnect::ReconnectView,
    /// Whether the last frame drew the compact profile
    /// ([`crate::ui::compact`]).
    pub(in crate::ui) compact: bool,
    /// Whether Ctrl+B hid the session sidebar.
    pub(in crate::ui) sidebar_hidden: bool,
    /// Whether the last frame drew the sidebar.
    pub(in crate::ui) sidebar_shown: bool,
    /// The sidebar's sessions in their rows' order, for Alt+↑/↓.
    pub(in crate::ui) sidebar_order: Vec<SessionId>,
    /// The find bar, while Ctrl+F has it open.
    pub(in crate::ui) find: Option<Box<super::find::FindState>>,
    /// The sidebar's subagent trees and expanded roots.
    pub(in crate::ui) sidebar_trees: super::sidebar::SidebarTrees,
}

/// Per-frame targets of the UX review's additions.
#[derive(Default)]
pub(in crate::ui) struct UxHits {
    /// The empty session picker's *ctrl+a shows all directories*.
    pub(in crate::ui) session_empty_scope: Option<Rect>,
    /// The permission-mode picker's rows, by their place in the list.
    pub(in crate::ui) mode_rows: Vec<(Rect, usize)>,
    /// The start screen's session rows.
    pub(in crate::ui) start_rows: Vec<(Rect, SessionId)>,
    /// The disconnect banner's *Retry now*.
    pub(in crate::ui) reconnect_retry: Option<Rect>,
    /// The composer's *Retry* for a session whose resume failed.
    pub(in crate::ui) resume_retry: Option<Rect>,
    /// The bar's `✋ N` badge.
    pub(in crate::ui) waiting_badge: Option<Rect>,
    /// The sidebar's session rows.
    pub(in crate::ui) sidebar_rows: Vec<(Rect, SessionId)>,
    /// The Archived page's *Unarchive* button, and its final result's
    /// rows, which the wheel scrolls.
    pub(in crate::ui) archived_unarchive: Option<Rect>,
    pub(in crate::ui) archived_result: Option<Rect>,
    /// The sidebar's chips by root, the chevrons before them, and an
    /// expanded root's subagent rows (root, subagent).
    pub(in crate::ui) sidebar_chips: Vec<(Rect, SessionId, super::sidebar::SidebarChip)>,
    pub(in crate::ui) sidebar_chevrons: Vec<(Rect, SessionId)>,
    pub(in crate::ui) sidebar_subagents: Vec<(Rect, SessionId, SessionId)>,
}

/// How many recently used commands an empty palette search lists first.
const RECENT_COMMANDS: usize = 5;

impl UxState {
    pub(in crate::ui) fn note_recent_command(&mut self, name: &'static str) {
        self.recent_commands.retain(|recent| *recent != name);
        self.recent_commands.insert(0, name);
        self.recent_commands.truncate(RECENT_COMMANDS);
    }
}

impl App {
    pub(in crate::ui) fn open_keys_panel(&mut self) {
        self.ux.keys_filter.set_buffer(String::new());
        self.ux.keys_scroll = 0;
        self.modal = Modal::Keys;
    }

    pub(super) fn handle_keys_panel_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.modal = Modal::None,
            // `?` in the empty filter is the way to start a message with a
            // literal `?`, as `/` is in the palette.
            KeyCode::Char('?')
                if is_printable_key(key) && self.ux.keys_filter.as_str().is_empty() =>
            {
                self.modal = Modal::None;
                self.mutate_input(|input| input.insert('?'));
            }
            KeyCode::Up => self.ux.keys_scroll = self.ux.keys_scroll.saturating_sub(1),
            KeyCode::Down => self.ux.keys_scroll = self.ux.keys_scroll.saturating_add(1),
            KeyCode::PageUp => self.ux.keys_scroll = self.ux.keys_scroll.saturating_sub(10),
            KeyCode::PageDown => self.ux.keys_scroll = self.ux.keys_scroll.saturating_add(10),
            _ => {
                let before = self.ux.keys_filter.as_str().to_owned();
                super::keys::edit_plain_input(&mut self.ux.keys_filter, key);
                if self.ux.keys_filter.as_str() != before {
                    self.ux.keys_scroll = 0;
                }
            }
        }
    }

    pub(super) fn render_keys_panel(&mut self, frame: &mut ratatui::Frame) {
        let screen = frame.area();
        // Compact: full width, between the title row and the bottom bar.
        let area = if compact_width(screen) {
            Rect::new(
                screen.x,
                screen.y.saturating_add(1),
                screen.width,
                screen.height.saturating_sub(2),
            )
        } else {
            centered(screen, 84, 80)
        };
        paint_panel(frame, area, &self.theme);
        let filter = self.ux.keys_filter.as_str().to_owned();
        let title = if filter.is_empty() {
            "Keys · /keys or ? in an empty composer".to_owned()
        } else {
            format!("Keys · {filter}")
        };
        let block = crate::ui::panel_block()
            .border_style(self.theme.accent())
            .title(crate::ui::fitted_panel_title(title, area.width))
            .title_bottom(
                Line::from(Span::styled(
                    " type to filter · esc: close ",
                    self.theme.internal(),
                ))
                .right_aligned(),
            );
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let inner = Rect::new(
            inner.x.saturating_add(1),
            inner.y,
            inner.width.saturating_sub(2),
            inner.height,
        );
        // Composer and Transcript on the left, Pickers and Approvals on the
        // right; one column when the panel is too narrow for two.
        let two_columns = inner.width >= 64;
        let columns: Vec<Vec<KeySection>> = if two_columns {
            vec![
                vec![KeySection::Composer, KeySection::Transcript],
                vec![KeySection::Pickers, KeySection::Approvals],
            ]
        } else {
            vec![KeySection::ALL.to_vec()]
        };
        let column_width = if two_columns {
            inner.width / 2
        } else {
            inner.width
        };
        let mut any = false;
        for (index, sections) in columns.iter().enumerate() {
            let lines = self.key_section_lines(sections, &filter, column_width);
            any |= !lines.is_empty();
            let x = inner.x + column_width * u16::try_from(index).unwrap_or(0);
            frame.render_widget(
                Paragraph::new(lines).scroll((self.ux.keys_scroll, 0)),
                Rect::new(x, inner.y, column_width.saturating_sub(1), inner.height),
            );
        }
        if !any {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!("No key matches “{filter}”."),
                    self.theme.muted(),
                )),
                inner,
            );
        }
    }

    fn key_section_lines(
        &self,
        sections: &[KeySection],
        filter: &str,
        width: u16,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for section in sections {
            let bindings = section_bindings(*section, filter);
            if bindings.is_empty() {
                continue;
            }
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(
                section.title(),
                self.theme.accent().add_modifier(Modifier::BOLD),
            )));
            let keys_width = bindings
                .iter()
                .map(|binding| UnicodeWidthStr::width(binding.keys))
                .max()
                .unwrap_or(0)
                + 2;
            let action_width = usize::from(width).saturating_sub(keys_width + 1);
            for binding in bindings {
                let pad = keys_width.saturating_sub(UnicodeWidthStr::width(binding.keys));
                lines.push(Line::from(vec![
                    Span::styled(
                        binding.keys.to_owned(),
                        self.theme.body().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(
                        truncate_with_ellipsis(binding.action, action_width),
                        self.theme.body(),
                    ),
                ]));
            }
        }
        lines
    }
}
