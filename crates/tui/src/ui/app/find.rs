//! Find in conversation (Ctrl+F): a find bar takes the composer's place,
//! counts where the query shows in the conversation as it is drawn
//! (case-insensitive), and Enter and Shift+Enter (or ↓ and ↑) scroll to
//! the next and the previous; every hit in view is tinted, the current one
//! solid. Esc closes it.

use super::*;

/// One place the query shows: its line in the conversation chain, and
/// which of that line's hits it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) struct FindHit {
    pub(in crate::ui) line: usize,
    pub(in crate::ui) nth: usize,
}

/// The open find bar.
#[derive(Default)]
pub(in crate::ui) struct FindState {
    pub(in crate::ui) query: InputState,
    pub(in crate::ui) hits: Vec<FindHit>,
    pub(in crate::ui) current: usize,
}

/// The starts of `query`'s non-overlapping hits in `text`, as indexes into
/// its characters; `query` is lowercase.
fn char_hits(text: &[char], query: &[char]) -> Vec<usize> {
    let mut hits = Vec::new();
    if query.is_empty() || text.len() < query.len() {
        return hits;
    }
    let mut start = 0;
    while start + query.len() <= text.len() {
        if text[start..start + query.len()]
            .iter()
            .zip(query)
            .all(|(text, query)| lowercase(*text) == *query)
        {
            hits.push(start);
            start += query.len();
        } else {
            start += 1;
        }
    }
    hits
}

fn lowercase(character: char) -> char {
    if character.is_ascii() {
        character.to_ascii_lowercase()
    } else {
        character.to_lowercase().next().unwrap_or(character)
    }
}

impl App {
    /// Ctrl+F: opens the find bar, or closes it.
    pub(super) fn toggle_find(&mut self) {
        self.ux.find = match self.ux.find.take() {
            Some(_) => None,
            None => Some(Box::default()),
        };
    }

    /// A key while the find bar is open; whether it was the bar's.
    pub(super) fn handle_find_key(&mut self, key: KeyEvent) -> bool {
        let Some(find) = self.ux.find.as_mut() else {
            return false;
        };
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => {
                self.ux.find = None;
            }
            KeyCode::Enter if shift => self.step_find(false),
            KeyCode::Enter | KeyCode::Down => self.step_find(true),
            KeyCode::Up => self.step_find(false),
            _ => {
                let before = find.query.as_str().to_owned();
                super::keys::edit_plain_input(&mut find.query, key);
                if find.query.as_str() != before {
                    self.refresh_find_hits();
                    // A new query starts at its first hit below the view's
                    // top.
                    let top = self.conversation_scroll.offset;
                    if let Some(find) = self.ux.find.as_mut() {
                        find.current = find
                            .hits
                            .iter()
                            .position(|hit| hit.line >= top)
                            .unwrap_or(0);
                    }
                    self.scroll_to_find_hit();
                }
            }
        }
        true
    }

    /// Moves to the next hit, or the previous, and scrolls to it.
    fn step_find(&mut self, forward: bool) {
        self.refresh_find_hits();
        let Some(find) = self.ux.find.as_mut() else {
            return;
        };
        let count = find.hits.len();
        if count == 0 {
            return;
        }
        find.current = if forward {
            (find.current + 1) % count
        } else {
            find.current.checked_sub(1).unwrap_or(count - 1)
        };
        self.scroll_to_find_hit();
    }

    /// Counts the query's hits in the conversation as it is drawn now.
    pub(super) fn refresh_find_hits(&mut self) {
        let width = self
            .hit_map
            .conversation
            .map_or(0, |viewport| viewport.width);
        let Some(query) = self.ux.find.as_ref().map(|find| {
            find.query
                .as_str()
                .chars()
                .map(lowercase)
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        let mut hits = Vec::new();
        if !query.is_empty() {
            let mut text = Vec::new();
            self.visit_conversation_lines(width, |line_index, line| {
                text.clear();
                text.extend(line.spans.iter().flat_map(|span| span.content.chars()));
                hits.extend(
                    char_hits(&text, &query)
                        .into_iter()
                        .enumerate()
                        .map(|(nth, _)| FindHit {
                            line: line_index,
                            nth,
                        }),
                );
            });
        }
        if let Some(find) = self.ux.find.as_mut() {
            find.current = find.current.min(hits.len().saturating_sub(1));
            find.hits = hits;
        }
    }

    /// Scrolls the conversation so the current hit is in view, a third of
    /// the way down.
    fn scroll_to_find_hit(&mut self) {
        let Some(hit) = self
            .ux
            .find
            .as_ref()
            .and_then(|find| find.hits.get(find.current).copied())
        else {
            return;
        };
        let height = self
            .hit_map
            .conversation
            .map_or(0, |viewport| usize::from(viewport.height));
        self.conversation_scroll.following = false;
        self.conversation_scroll.offset = hit.line.saturating_sub(height / 3);
    }

    /// Tints the hits the conversation pane shows, the current one solid.
    pub(super) fn tint_find_hits(&self, frame: &mut ratatui::Frame) {
        let (Some(find), Some(viewport)) = (self.ux.find.as_ref(), self.hit_map.conversation)
        else {
            return;
        };
        let query = find
            .query
            .as_str()
            .chars()
            .map(lowercase)
            .collect::<Vec<_>>();
        if query.is_empty() {
            return;
        }
        let current = find.hits.get(find.current).copied();
        let buffer = frame.buffer_mut();
        for y in viewport.y..viewport.bottom() {
            // The row's characters, each with its cell.
            let mut cells = Vec::new();
            for x in viewport.x..viewport.right() {
                if let Some(character) = buffer[(x, y)].symbol().chars().next() {
                    cells.push((x, character));
                }
            }
            let text = cells
                .iter()
                .map(|(_, character)| *character)
                .collect::<Vec<_>>();
            let line = self.conversation_scroll.offset + usize::from(y - viewport.y);
            for (nth, start) in char_hits(&text, &query).into_iter().enumerate() {
                let style = if current == Some(FindHit { line, nth }) {
                    self.theme
                        .warning()
                        .add_modifier(Modifier::REVERSED | Modifier::BOLD)
                } else {
                    self.theme.text_selection()
                };
                for (x, _) in &cells[start..start + query.len()] {
                    buffer[(*x, y)].set_style(style);
                }
            }
        }
    }

    /// Draws the find bar over the composer's place.
    pub(super) fn render_find_bar(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.refresh_find_hits();
        let theme = self.theme.clone();
        let Some(find) = self.ux.find.as_mut() else {
            return;
        };
        let count = if find.hits.is_empty() {
            if find.query.as_str().is_empty() {
                String::new()
            } else {
                "no hits · ".to_owned()
            }
        } else {
            format!("{}/{} · ", find.current + 1, find.hits.len())
        };
        frame.render_widget(ratatui::widgets::Clear, area);
        crate::ui::input::render(
            frame,
            area,
            &mut find.query,
            true,
            "Find in conversation",
            Some("Find…"),
            &theme,
        );
        if area.height >= 2 && area.width > 4 {
            let hint = format!("{count}enter/↓ next · ⇧enter/↑ previous · esc close");
            let hint = truncate_with_ellipsis(&hint, usize::from(area.width - 4));
            let width = u16::try_from(UnicodeWidthStr::width(hint.as_str())).unwrap_or(0);
            frame.render_widget(
                Paragraph::new(Line::styled(hint, theme.muted())),
                Rect::new(
                    area.right().saturating_sub(width + 2),
                    area.bottom() - 1,
                    width,
                    1,
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::char_hits;

    #[test]
    fn hits_ignore_case_and_do_not_overlap() {
        let text = "Sweep, sweep and SWEEPsweep".chars().collect::<Vec<_>>();
        let query = "sweep".chars().collect::<Vec<_>>();
        assert_eq!(char_hits(&text, &query), [0, 7, 17, 22]);
        let query = "aa".chars().collect::<Vec<_>>();
        assert_eq!(
            char_hits(&"aaaa".chars().collect::<Vec<_>>(), &query),
            [0, 2]
        );
        assert!(char_hits(&text, &[]).is_empty());
    }
}
