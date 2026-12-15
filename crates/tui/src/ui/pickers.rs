//! Session/agent/provider picker presentation, filtering, and tree flattening.

use std::collections::HashSet;

use cookie_agent_client_state::rows::{SessionSortGroup, session_sort_key};
use cookie_agent_protocol::{
    AgentDescriptor, AvailableModelDescriptor, ModelSelection, ProviderDescriptor, SessionId,
    SessionMeta, SessionTree,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{List, ListItem, ListState},
};

use crate::theme::Theme;

use super::input::{self, InputState, RenderedInput};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SearchPickerFocus {
    #[default]
    Input,
    List,
}

/// Reusable single-line search state for picker panels.
#[derive(Default)]
pub(crate) struct SearchPickerState {
    input: InputState,
    focus: SearchPickerFocus,
}

impl SearchPickerState {
    pub(crate) fn query(&self) -> &str {
        self.input.as_str()
    }

    pub(crate) fn input_mut(&mut self) -> &mut InputState {
        &mut self.input
    }

    pub(crate) fn focus(&self) -> SearchPickerFocus {
        self.focus
    }

    pub(crate) fn focus_input(&mut self) {
        self.focus = SearchPickerFocus::Input;
    }

    pub(crate) fn focus_list(&mut self) {
        self.focus = SearchPickerFocus::List;
    }

    pub(crate) fn reset(&mut self) {
        self.input.set_buffer(String::new());
        self.focus_input();
    }
}

pub(crate) fn render_search_input(
    frame: &mut Frame,
    area: Rect,
    state: &mut SearchPickerState,
    theme: &Theme,
    catalog_refresh: bool,
) -> RenderedInput {
    let title = match (state.focus, catalog_refresh) {
        (SearchPickerFocus::Input, false) => "Search · Down/Tab: results · Enter: open",
        (SearchPickerFocus::List, false) => "Search · Esc/BackTab: edit",
        (SearchPickerFocus::Input, true) => "F5: refresh · Search · Down/Tab: results",
        (SearchPickerFocus::List, true) => "F5: refresh · Search · Esc/BackTab: edit",
    };
    input::render(
        frame,
        area,
        &mut state.input,
        state.focus == SearchPickerFocus::Input,
        title,
        Some("Filter…"),
        theme,
    )
}

/// Case-insensitive substring matching over provider ID and display name.
pub(crate) fn provider_matches(provider: &ProviderDescriptor, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let query = query.trim().to_lowercase();
    provider
        .display_name
        .as_str()
        .to_lowercase()
        .contains(&query)
        || provider.id.as_str().to_lowercase().contains(&query)
}

/// Case-insensitive substring matching over agent IDs and descriptions.
pub(crate) fn agent_matches(agent: &AgentDescriptor, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let query = query.trim().to_lowercase();
    agent.id.as_str().to_lowercase().contains(&query)
        || agent.description.to_lowercase().contains(&query)
}

/// Case-insensitive substring matching over model display names and canonical keys.
pub(crate) fn model_matches(
    selection: &ModelSelection,
    descriptor: Option<&AvailableModelDescriptor>,
    query: &str,
) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let query = query.trim().to_lowercase();
    selection.model.to_string().to_lowercase().contains(&query)
        || descriptor.is_some_and(|descriptor| {
            descriptor.display_name.to_lowercase().contains(&query)
                || selection.variant.as_ref().is_some_and(|selected| {
                    descriptor.variants.iter().any(|variant| {
                        variant.id == *selected
                            && variant.display_name.to_lowercase().contains(&query)
                    })
                })
        })
}

/// Session picker matching over title and the untitled placeholder.
pub(crate) fn session_matches(session: &SessionMeta, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let query = query.trim().to_lowercase();
    session
        .title
        .as_ref()
        .map_or("untitled", |title| title.as_str())
        .to_lowercase()
        .contains(&query)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SessionSearchRow {
    Header {
        group: SessionSortGroup,
        day: SessionSearchDay,
    },
    Session {
        session_id: SessionId,
        label: String,
        /// Where `label` holds the mark of a session a daemon restart
        /// interrupted, which draws in its own colour.
        interrupted: Option<std::ops::Range<usize>>,
        /// The compact profile's columns: where `label`'s marks and title
        /// end, then the agent (and directory) and the day, each drawn in
        /// a column of its own.
        compact: Box<CompactSessionColumns>,
    },
}

/// A session row's columns in the compact profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactSessionColumns {
    /// The end of the marks and title in the row's label.
    pub(crate) title_end: usize,
    /// Its agent, and its directory while every directory is listed.
    pub(crate) details: String,
    /// The day of its last activity.
    pub(crate) day: SessionSearchDay,
}

impl SessionSearchRow {
    pub(crate) fn session_id(&self) -> Option<SessionId> {
        match self {
            Self::Header { .. } => None,
            Self::Session { session_id, .. } => Some(*session_id),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionSearchDay {
    Today,
    Yesterday,
    Date(Date),
}

impl SessionSearchDay {
    /// The day as the compact profile's date column says it.
    pub(crate) fn short(self) -> String {
        match self {
            Self::Today => "Today".to_owned(),
            Self::Yesterday => "Yest.".to_owned(),
            Self::Date(date) => date.strftime("%b %-d").to_string(),
        }
    }

    pub(crate) fn heading(self, group: SessionSortGroup) -> String {
        let group = group_heading(group);
        let day = match self {
            Self::Today => "Today".to_owned(),
            Self::Yesterday => "Yesterday".to_owned(),
            Self::Date(date) => date.strftime("%b %-d").to_string(),
        };
        format!("{group} · {day}")
    }
}

/// A group's heading, which the compact profile shows alone.
pub(crate) fn group_heading(group: SessionSortGroup) -> &'static str {
    match group {
        SessionSortGroup::Pinned => "Pinned",
        SessionSortGroup::Attention => "Attention",
        SessionSortGroup::History => "History",
    }
}

/// Search root sessions by title, using the shared order and its timestamps
/// for local-day headings within each priority group. With `homes` (the
/// picker lists every directory's sessions), each row also names its
/// session's directory under the home of its runtime (`~/…`).
pub(crate) fn session_search_rows<'a>(
    sessions: impl IntoIterator<Item = &'a SessionMeta>,
    held_unread: Option<SessionId>,
    query: &str,
    now: Timestamp,
    time_zone: &TimeZone,
    homes: Option<&cookie_agent_client_state::paths::RuntimeHomes>,
    projects: &[cookie_agent_protocol::ProjectInfo],
) -> Vec<SessionSearchRow> {
    let today = now.to_zoned(time_zone.clone()).date();
    let yesterday = today.yesterday().ok();
    let mut sessions = sessions
        .into_iter()
        .filter(|session| session_matches(session, query))
        .map(|session| (session_sort_key(session, held_unread), session))
        .collect::<Vec<_>>();
    sessions.sort_by_key(|(key, _)| *key);

    let mut rows = Vec::new();
    let mut current_heading = None;
    for ((group, stamp), session) in sessions {
        let date = stamp.0.to_zoned(time_zone.clone()).date();
        let day = if date == today {
            SessionSearchDay::Today
        } else if Some(date) == yesterday {
            SessionSearchDay::Yesterday
        } else {
            SessionSearchDay::Date(date)
        };
        if current_heading != Some((group, date)) {
            rows.push(SessionSearchRow::Header { group, day });
            current_heading = Some((group, date));
        }
        let title = session
            .title
            .as_ref()
            .map_or_else(|| "untitled".to_owned(), ToString::to_string);
        let degraded = if session.skipped_events.is_empty() {
            ""
        } else {
            " !"
        };
        let directory = match homes {
            Some(homes) => format!(" · {}", homes.session_place(session)),
            None => String::new(),
        };
        // The project leads the details, its emoji first.
        let project =
            cookie_agent_client_state::projects::find_project(projects, session.project.as_ref())
                .map(|project| {
                    format!(
                        "{} · ",
                        cookie_agent_client_state::projects::project_label(Some(project))
                    )
                })
                .unwrap_or_default();
        // A session a cron job started leads with a clock (one a webhook
        // started with a bolt), a pinned one
        // with a pin before it, and an unread one with a dot before that.
        let cron = if session.cron.is_some() {
            format!("{} ", crate::ui::app::cron_panel::CRON_RUN_MARK)
        } else if session.webhook.is_some() {
            format!("{} ", crate::ui::app::webhook_panel::WEBHOOK_RUN_MARK)
        } else {
            String::new()
        };
        // How many subagents its tree holds, and how many run (client
        // protocol 1.119.0).
        let subagents = match (session.subagents, session.running_subagents) {
            (0, _) => String::new(),
            (1, 0) => " · 1 subagent".to_owned(),
            (all, 0) => format!(" · {all} subagents"),
            (all, running) => format!(
                " · {all} subagent{}, {running} running",
                if all == 1 { "" } else { "s" }
            ),
        };
        let unread = if session.unread { "● " } else { "" };
        let pin = if session.pinned {
            format!("{PIN_MARK} ")
        } else {
            String::new()
        };
        let marker = activity_marker(session);
        let lead = format!("{unread}{pin}{cron}{title}{degraded}");
        let interrupted = cookie_agent_client_state::queue_box::interrupted_by_restart(session)
            .then(|| marker.find(crate::ui::app::INTERRUPTED_MARK))
            .flatten()
            .map(|at| {
                let start = lead.len() + at;
                start..start + crate::ui::app::INTERRUPTED_MARK.len()
            });
        let agent = &session.creation_selection.agent;
        // The Archived list says when each was archived.
        let archived = session.archived_at.map_or_else(String::new, |at| {
            format!(
                " · archived {}",
                cookie_agent_client_state::format::relative_time(now, at)
            )
        });
        rows.push(SessionSearchRow::Session {
            session_id: session.session_id,
            label: format!(
                "{lead}{marker}  ({project}{agent} · {}{subagents}{archived}{directory})",
                short_id(session)
            ),
            interrupted,
            compact: Box::new(CompactSessionColumns {
                title_end: lead.len() + marker.len(),
                details: format!("{project}{agent}{archived}{directory}"),
                day,
            }),
        });
    }
    rows
}

/// What leads a pinned session's row.
pub(crate) const PIN_MARK: &str = "📌";

/// The marker a session row carries after its title: `✋` while an approval
/// or a question waits for the user in it or below it, `⏳` while a run is
/// going, `⏸` while its automatic runs are held, `↻` instead while a daemon
/// restart interrupted it (`interrupted_by_restart`), `⏰` while nothing runs but
/// a producer will start the next run (an active goal, a background call, a
/// subagent, or an external producer), and nothing otherwise. Waiting for
/// the user takes precedence, then running, then the hold.
pub(crate) fn activity_marker(session: &SessionMeta) -> &'static str {
    use cookie_agent_client_state::activity::{SessionActivity, session_activity};
    match session_activity(session) {
        SessionActivity::NeedsYou(_) => " ✋",
        SessionActivity::Running => " ⏳",
        SessionActivity::Held(_)
            if cookie_agent_client_state::queue_box::interrupted_by_restart(session) =>
        {
            " ↻"
        }
        SessionActivity::Held(_) => " ⏸",
        SessionActivity::Waiting(_) => " ⏰",
        SessionActivity::Problem(_) | SessionActivity::None => "",
    }
}

/// The session's short handle for subdued secondary display, falling back to
/// the first eight characters of the UUID for pre-handle sessions.
pub(crate) fn short_id(meta: &SessionMeta) -> String {
    meta.short_id
        .clone()
        .unwrap_or_else(|| meta.session_id.to_string().chars().take(8).collect())
}

/// A right-aligned, dimmed key hint on a picker panel's bottom border, so
/// every chooser explains itself without docs.
fn footer_hint(theme: &Theme, hint: Option<&str>) -> Option<Line<'static>> {
    hint.map(|hint| Line::from(Span::styled(hint.to_owned(), theme.internal())).right_aligned())
}

/// Rows never hard-clip mid-word at the panel edge: each label is ellipsized
/// to the space left after the selection marker's two columns.
fn ellipsized(entries: Vec<String>, inner_width: u16) -> Vec<String> {
    let available = usize::from(inner_width.saturating_sub(2));
    entries
        .into_iter()
        .map(|entry| super::app::truncate_with_ellipsis(&entry, available))
        .collect()
}

/// The textual chrome of a picker panel: its title, the message shown when
/// there is nothing to list, and the bottom-border key hint.
pub(crate) struct PickerChrome<'a> {
    pub(crate) title: &'a str,
    pub(crate) empty_message: Option<&'a str>,
    pub(crate) hint: Option<&'a str>,
}

pub(crate) fn render(
    frame: &mut Frame,
    chrome: PickerChrome<'_>,
    entries: Vec<String>,
    area: Rect,
    state: &mut ListState,
    theme: &Theme,
) -> Vec<(Rect, usize)> {
    let entries = ellipsized(entries, inner_rect(area).width);
    render_lines(
        frame,
        chrome,
        entries.into_iter().map(Line::from).collect(),
        area,
        state,
        theme,
        theme.selected(),
    )
}

pub(crate) fn render_lines(
    frame: &mut Frame,
    chrome: PickerChrome<'_>,
    entries: Vec<Line<'static>>,
    area: Rect,
    state: &mut ListState,
    theme: &Theme,
    highlight_style: Style,
) -> Vec<(Rect, usize)> {
    super::app::paint_panel(frame, area, theme);
    let entry_count = entries.len();
    if entry_count == 0 {
        let content = chrome.empty_message.map_or_else(
            || {
                Line::from(vec![
                    Span::styled("No matches. ", theme.muted()),
                    Span::styled("Backspace or Ctrl-U clears the filter.", theme.internal()),
                ])
            },
            |message| Line::from(Span::styled(message.to_owned(), theme.muted())),
        );
        let mut block = crate::ui::panel_block()
            .border_style(theme.panel_border())
            .title(crate::ui::fitted_panel_title(chrome.title, area.width));
        if let Some(hint) = footer_hint(theme, chrome.hint) {
            block = block.title_bottom(crate::ui::fitted_panel_title(hint, area.width));
        }
        frame.render_widget(ratatui::widgets::Paragraph::new(content).block(block), area);
        return Vec::new();
    }
    let inner = inner_rect(area);
    let mut block = crate::ui::panel_block()
        .border_style(theme.panel_border())
        .title(crate::ui::fitted_panel_title(chrome.title, area.width));
    if let Some(hint) = footer_hint(theme, chrome.hint) {
        block = block.title_bottom(crate::ui::fitted_panel_title(hint, area.width));
    }
    frame.render_stateful_widget(
        List::new(entries.into_iter().map(ListItem::new).collect::<Vec<_>>())
            .highlight_symbol("> ")
            // Rows keep their column even when only unselectable rows show.
            .highlight_spacing(ratatui::widgets::HighlightSpacing::Always)
            .highlight_style(highlight_style)
            .block(block),
        area,
        state,
    );
    (state.offset()..entry_count)
        .take(usize::from(inner.height))
        .enumerate()
        .map(|(row, index)| {
            (
                Rect::new(
                    inner.x,
                    inner.y + u16::try_from(row).unwrap_or(u16::MAX),
                    inner.width,
                    1,
                ),
                index,
            )
        })
        .collect()
}

pub(crate) fn move_selection(state: &mut ListState, len: usize, up: bool) {
    if len == 0 {
        state.select(None);
        return;
    }
    let selected = state.selected().unwrap_or(0);
    state.select(Some(if up {
        selected.saturating_sub(1)
    } else {
        (selected + 1).min(len - 1)
    }));
}

pub(crate) fn cycle_selection(state: &mut ListState, len: usize, backward: bool) {
    if len == 0 {
        state.select(None);
        return;
    }
    let selected = state.selected().unwrap_or(0) % len;
    state.select(Some(if backward {
        (selected + len - 1) % len
    } else {
        (selected + 1) % len
    }));
}

pub(crate) fn clamp_tree_view(
    selection: &mut usize,
    offset: &mut usize,
    entry_count: usize,
    viewport_height: usize,
) {
    if entry_count == 0 {
        *selection = 0;
        *offset = 0;
        return;
    }
    *selection = (*selection).min(entry_count - 1);
    if viewport_height == 0 {
        *offset = 0;
        return;
    }
    let max_offset = entry_count.saturating_sub(viewport_height);
    *offset = (*offset).min(max_offset);
    if *selection < *offset {
        *offset = *selection;
    } else if *selection >= *offset + viewport_height {
        *offset = (*selection + 1).saturating_sub(viewport_height);
    }
}

/// One row of the Agents panel, as [`flatten_tree`] lists it. The row's
/// metadata stays in the tree; a row borrows it only when drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TreeEntry {
    pub session_id: SessionId,
    pub depth: usize,
    pub has_children: bool,
    /// The fold line of `session_id`'s idle and archived subagents, in
    /// place of a session row.
    pub fold: Option<TreeFold>,
}

/// A parent's fold line: how many of its subagents are idle and archived
/// (`docs/site/specs/large-sessions.md` section 3.6), and whether they show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TreeFold {
    pub idle: usize,
    pub archived: usize,
    /// Whether the user opened the groups. Open, the counts are the
    /// groups'; folded, only the subagents the line hides.
    pub open: bool,
}

/// Which of a parent's Idle and Archived groups show in [`flatten_tree`].
pub(crate) struct TreeFolds<'a> {
    /// Parents whose Idle and Archived subagents the user opened.
    pub open: &'a HashSet<SessionId>,
    /// The watched session: it shows, with the sessions above it, even in
    /// a folded group.
    pub reveal: Option<SessionId>,
}

/// The sessions of `tree` in row order, depth first, skipping the children
/// of `collapsed` sessions and the sessions `keep` refuses (their children
/// still list). Each parent lists its running subagents, then a fold line
/// for its idle and archived ones, which follow it while `folds` opens
/// them; children keep the tree's order within their group.
pub(crate) fn flatten_tree(
    tree: &SessionTree,
    depth: usize,
    collapsed: &HashSet<SessionId>,
    folds: &TreeFolds<'_>,
    keep: &dyn Fn(&SessionMeta) -> bool,
    entries: &mut Vec<TreeEntry>,
) {
    use cookie_agent_client_state::subagents::SubagentGroup;
    let session_id = tree.session.session_id;
    if keep(&tree.session) {
        entries.push(TreeEntry {
            session_id,
            depth,
            has_children: !tree.children.is_empty(),
            fold: None,
        });
    }
    if collapsed.contains(&session_id) {
        return;
    }
    let in_group = |group: SubagentGroup| {
        tree.children
            .iter()
            .filter(move |child| shown_group(child) == group)
    };
    for child in in_group(SubagentGroup::Running) {
        flatten_tree(child, depth + 1, collapsed, folds, keep, entries);
    }
    let open = folds.open.contains(&session_id);
    let revealed = |child: &SessionTree| {
        folds
            .reveal
            .is_some_and(|reveal| contains_session(child, reveal))
    };
    let hidden = |child: &&SessionTree| !open && !revealed(child);
    // Open, the line counts the groups; folded, what it hides. A session
    // that never shows (`keep`) and has nothing below it is not counted.
    let counted = |child: &&SessionTree| {
        (open || hidden(child)) && (keep(&child.session) || !child.children.is_empty())
    };
    let fold = TreeFold {
        idle: in_group(SubagentGroup::Idle).filter(counted).count(),
        archived: in_group(SubagentGroup::Archived).filter(counted).count(),
        open,
    };
    let shown = |child: &&SessionTree| !hidden(child);
    let folded = [SubagentGroup::Idle, SubagentGroup::Archived]
        .into_iter()
        .flat_map(in_group);
    if open && fold.idle + fold.archived > 0 {
        entries.push(TreeEntry {
            session_id,
            depth: depth + 1,
            has_children: false,
            fold: Some(fold),
        });
    }
    for child in folded.filter(shown) {
        flatten_tree(child, depth + 1, collapsed, folds, keep, entries);
    }
    if !open && fold.idle + fold.archived > 0 {
        entries.push(TreeEntry {
            session_id,
            depth: depth + 1,
            has_children: false,
            fold: Some(fold),
        });
    }
}

/// The group `tree`'s session shows in among its siblings: an idle one
/// with a running session below it shows with the running ones, so the
/// running one is never folded away.
fn shown_group(tree: &SessionTree) -> cookie_agent_client_state::subagents::SubagentGroup {
    use cookie_agent_client_state::subagents::{SubagentGroup, subagent_group};
    match subagent_group(&tree.session) {
        SubagentGroup::Idle
            if tree
                .children
                .iter()
                .any(|child| shown_group(child) == SubagentGroup::Running) =>
        {
            SubagentGroup::Running
        }
        group => group,
    }
}

/// Whether `session_id` is `tree`'s session or one below it.
fn contains_session(tree: &SessionTree, session_id: SessionId) -> bool {
    tree.session.session_id == session_id
        || tree
            .children
            .iter()
            .any(|child| contains_session(child, session_id))
}

fn inner_rect(area: Rect) -> Rect {
    Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    )
}

#[cfg(test)]
mod tests;
