//! The compact profile ([`crate::ui::compact`], below 100 columns or 30
//! rows): the session picker's rows in columns, with the day at the right,
//! and its actions shrunk to their keys.

use std::ops::Range;

use crate::ui::pickers::CompactSessionColumns;

use super::session_delete::SessionPickerAction;
use super::*;

/// The date column's width: `Today`, `Yest.`, `Dec 12`.
const DATE_WIDTH: usize = 6;

impl App {
    /// A session picker row in the compact profile: the marks and title,
    /// then the agent (and directory) and the day in columns of their own.
    pub(super) fn compact_session_row(
        &self,
        label: &str,
        interrupted: Option<Range<usize>>,
        columns: &CompactSessionColumns,
        selected: bool,
        width: usize,
    ) -> Line<'static> {
        let prefix = if selected { "> " } else { "  " };
        let details_width = (width / 4).max(10);
        let title_width = width.saturating_sub(2 + 2 + details_width + 1 + DATE_WIDTH);
        let title =
            truncate_with_ellipsis(label.get(..columns.title_end).unwrap_or(label), title_width);
        let title_pad = title_width.saturating_sub(UnicodeWidthStr::width(title.as_str()));
        let details = truncate_with_ellipsis(&columns.details, details_width);
        let details_pad = details_width.saturating_sub(UnicodeWidthStr::width(details.as_str()));
        let mut spans = vec![Span::raw(prefix)];
        // A restart's mark draws in its own colour while the cut leaves it
        // whole.
        match interrupted.filter(|mark| title.get(mark.clone()) == Some(super::INTERRUPTED_MARK)) {
            Some(mark) => {
                spans.push(Span::raw(title[..mark.start].to_owned()));
                spans.push(Span::styled(
                    title[mark.clone()].to_owned(),
                    self.theme.warning(),
                ));
                spans.push(Span::raw(title[mark.end..].to_owned()));
            }
            None => spans.push(Span::raw(title)),
        }
        spans.push(Span::raw(" ".repeat(title_pad + 2)));
        spans.push(Span::styled(details, self.theme.muted()));
        spans.push(Span::raw(" ".repeat(details_pad + 1)));
        spans.push(Span::styled(
            format!("{:>DATE_WIDTH$}", columns.day.short()),
            self.theme.muted(),
        ));
        Line::from(spans)
    }
}

impl SessionPickerAction {
    /// The action's button in the compact profile: its key, then a word.
    pub(super) fn compact_label(
        self,
        all_directories: bool,
        (unread, pinned): (bool, bool),
        archived: bool,
    ) -> String {
        match self {
            Self::Rename => " ^R rename ".to_owned(),
            Self::Delete => " ^D delete ".to_owned(),
            Self::ToggleRead if unread => " ^K read ".to_owned(),
            Self::ToggleRead => " ^K unread ".to_owned(),
            Self::TogglePin if pinned => " ^T unpin ".to_owned(),
            Self::TogglePin => " ^T pin ".to_owned(),
            Self::ToggleScope if all_directories => " ^A this dir ".to_owned(),
            Self::ToggleScope => " ^A all dirs ".to_owned(),
            Self::CycleProject => " ^P project ".to_owned(),
            Self::ShowOlder => " ^O older ".to_owned(),
            Self::ToggleArchive if archived => " ^X unarchive ".to_owned(),
            Self::ToggleArchive => " ^X archive ".to_owned(),
            Self::ToggleArchived if archived => " ^G active ".to_owned(),
            Self::ToggleArchived => " ^G archived ".to_owned(),
        }
    }
}
