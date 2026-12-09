//! User-owned goal commands, persistent summary bar, and read-only details.

use cookie_agent_client_state::rows::goal_bar_shows;
use cookie_agent_protocol::{
    GoalLifecycleAction, GoalState, GoalStatus, SessionGoalGetParams, SessionGoalLifecycleParams,
    SessionGoalSetParams, SessionId,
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
    App, GoalBarAction, MAX_TRANSIENT_NOTICES, Modal, RpcUpdate, paint_panel,
    truncate_with_ellipsis,
};
use crate::ui::slash::GoalCommand;
use crate::ui::transcript::wrapped_line;

#[derive(Debug, Default)]
pub(super) struct GoalDetailState {
    session_id: Option<SessionId>,
    /// The panel shows the session's deferred tools prompt, not its goal.
    prompt: bool,
    /// The panel shows a message that waits for the session's model (a
    /// queue row's), not its goal.
    queued: Option<QueuedDetail>,
    scroll: usize,
    max_scroll: usize,
    page_size: usize,
}

/// A waiting message the detail panel shows: its row's label, and its
/// body once `session.queue.read` returned it.
#[derive(Debug)]
struct QueuedDetail {
    message: cookie_agent_protocol::ProducerMessageId,
    title: String,
    body: Option<String>,
}

impl App {
    /// Why a goal command cannot run in the current view, if it cannot.
    pub(super) fn goal_command_blocker(&self) -> Option<&'static str> {
        let Some(session_id) = self.selected else {
            return Some("select a root session before using /goal");
        };
        if !self.watching_root_session() {
            return Some("goal commands are only available in root sessions");
        }
        if self.read_only_sessions.contains(&session_id) {
            return Some("cannot change a goal in a read-only session");
        }
        None
    }

    pub(in crate::ui) fn run_goal_command(&mut self, command: GoalCommand) {
        if let Some(reason) = self.goal_command_blocker() {
            self.status = reason.into();
            return;
        }
        let Some(session_id) = self.selected else {
            return;
        };
        if matches!(&command, GoalCommand::Objective(objective) if objective.trim().is_empty()) {
            self.status = "goal objective must not be empty".into();
            return;
        }
        let selection = if matches!(command, GoalCommand::Objective(_) | GoalCommand::Resume) {
            let Some(selection) = self.validated_draft_selection() else {
                self.status =
                    "select a draft agent/model before activating or resuming a goal".into();
                return;
            };
            Some(selection)
        } else {
            None
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = async {
                match command {
                    GoalCommand::Objective(objective) => client
                        .set_session_goal(SessionGoalSetParams {
                            session: session_id,
                            objective,
                            selection,
                        })
                        .await
                        .map(|result| Some(result.goal))
                        .map_err(|error| error.to_string()),
                    control => {
                        let action = match control {
                            GoalCommand::Pause => GoalLifecycleAction::Pause,
                            GoalCommand::Resume => GoalLifecycleAction::Resume,
                            GoalCommand::Cancel => GoalLifecycleAction::Cancel,
                            GoalCommand::Objective(_) => unreachable!(),
                        };
                        let goal = client
                            .get_session_goal(SessionGoalGetParams {
                                session: session_id,
                            })
                            .await
                            .map_err(|error| error.to_string())?
                            .goal
                            .ok_or_else(|| "no goal is set for this session".to_owned())?;
                        client
                            .change_session_goal_lifecycle(SessionGoalLifecycleParams {
                                session: session_id,
                                goal_id: goal.goal_id,
                                expected_revision: goal.revision,
                                action,
                                selection,
                            })
                            .await
                            .map(|result| Some(result.goal))
                            .map_err(|error| error.to_string())
                    }
                }
            }
            .await;
            let _ = updates.send(RpcUpdate::GoalFinished {
                session_id,
                result: Box::new(result),
            });
        });
    }

    pub(super) fn finish_goal_command(
        &mut self,
        session_id: SessionId,
        result: Result<Option<GoalState>, String>,
    ) {
        let status = match result {
            Ok(goal) => goal.as_ref().map_or_else(
                || "no goal is set for this session".to_owned(),
                |goal| format!("goal {}", status_name(goal.status)),
            ),
            Err(error) => {
                let message = format!("goal command failed: {error}");
                self.session_errors.record(&message);
                self.push_goal_notice(session_id, message.clone());
                message
            }
        };
        // Only durable events update the projection. An RPC response may arrive
        // after a newer event or a revert and must not overwrite that state.
        if self.selected == Some(session_id) {
            self.status = status;
        }
    }

    pub(super) fn goal_bar_visible(&self) -> bool {
        self.projected_goal()
            .is_some_and(|goal| goal_bar_shows(goal.status))
    }

    pub(super) fn render_goal_bar(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.goal_actions.clear();
        if area.width == 0 || area.height == 0 {
            return;
        }
        let Some(goal) = self
            .projected_goal()
            .filter(|goal| goal_bar_shows(goal.status))
            .cloned()
        else {
            return;
        };

        let actions = self.allowed_goal_actions();
        if self
            .goal_focus
            .is_some_and(|focused| !actions.contains(&focused))
        {
            self.goal_focus = Some(GoalBarAction::Details);
        }
        let controls = bar_controls(&actions, area.width);
        let controls_width = controls
            .iter()
            .map(|(_, label)| UnicodeWidthStr::width(*label))
            .sum::<usize>()
            .min(usize::from(area.width));
        let details_width = usize::from(area.width).saturating_sub(controls_width);
        let prefix = if area.width >= 12 && details_width >= 8 {
            "◎ "
        } else {
            ""
        };
        // The checklist's progress follows the objective, as the web's
        // badge counts it.
        let done = goal.items.iter().filter(|item| item.finished).count();
        let summary = if goal.items.is_empty() {
            single_line(&goal.objective)
        } else {
            format!(
                "{}  {done}/{}",
                single_line(&goal.objective),
                goal.items.len()
            )
        };
        let objective_width = details_width.saturating_sub(UnicodeWidthStr::width(prefix));
        let mut details = truncate_with_ellipsis(&summary, objective_width);
        details.push_str(
            &" ".repeat(objective_width.saturating_sub(UnicodeWidthStr::width(details.as_str()))),
        );
        let details_style = if self.goal_focus == Some(GoalBarAction::Details) {
            self.theme.assistant().patch(self.theme.block_hover())
        } else {
            self.theme.assistant()
        };
        let mut spans = vec![
            Span::styled(prefix, self.theme.accent()),
            Span::styled(details, details_style),
        ];
        if details_width > 0 {
            self.hit_map.goal_actions.push((
                Rect::new(area.x, area.y, details_width as u16, 1),
                GoalBarAction::Details,
            ));
        }
        let mut x = area.x.saturating_add(details_width as u16);
        for (action, label) in controls {
            let width = UnicodeWidthStr::width(label).min(usize::from(u16::MAX)) as u16;
            spans.push(Span::styled(
                label,
                action_style(&self.theme, self.goal_focus == Some(action)),
            ));
            self.hit_map
                .goal_actions
                .push((Rect::new(x, area.y, width, 1), action));
            x = x.saturating_add(width);
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(self.theme.panel()),
            area,
        );
    }

    pub(super) fn open_goal_detail(&mut self) {
        let Some(session_id) = self.selected.filter(|_| self.projected_goal().is_some()) else {
            self.status = "no goal is set for this root session".into();
            return;
        };
        self.goal_detail = GoalDetailState {
            session_id: Some(session_id),
            ..Default::default()
        };
        self.modal = Modal::GoalDetail;
    }

    pub(super) fn activate_goal_action(&mut self, action: GoalBarAction) {
        if action == GoalBarAction::Details {
            self.open_goal_detail();
            return;
        }
        let Some(session_id) = self.selected else {
            self.status = "select a root session before changing a goal".into();
            return;
        };
        if !self.watching_root_session() {
            self.status = "goal actions are only available in root sessions".into();
            return;
        }
        if self.read_only_sessions.contains(&session_id) {
            self.status = "cannot change a goal in a read-only session".into();
            return;
        }
        let Some(goal) = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.goal.as_ref())
        else {
            self.status = "no goal is set for this session".into();
            return;
        };
        let valid = matches!(
            (goal.status, action),
            (
                GoalStatus::Active,
                GoalBarAction::Pause | GoalBarAction::Cancel
            ) | (
                GoalStatus::Paused,
                GoalBarAction::Resume | GoalBarAction::Cancel
            )
        );
        if !valid {
            self.status = format!(
                "{} is unavailable while the goal is {}",
                goal_action_label(action).to_ascii_lowercase(),
                status_name(goal.status)
            );
            return;
        }
        self.run_goal_command(match action {
            GoalBarAction::Pause => GoalCommand::Pause,
            GoalBarAction::Resume => GoalCommand::Resume,
            GoalBarAction::Cancel => GoalCommand::Cancel,
            GoalBarAction::Details => unreachable!(),
        });
    }

    pub(super) fn cycle_goal_focus(&mut self, backwards: bool) {
        let actions = self.allowed_goal_actions();
        if actions.is_empty() {
            self.goal_focus = None;
            return;
        }
        let current = self
            .goal_focus
            .and_then(|focused| actions.iter().position(|action| *action == focused));
        let next = match current {
            None => 0,
            Some(0) if backwards => actions.len() - 1,
            Some(index) if backwards => index - 1,
            Some(index) => (index + 1) % actions.len(),
        };
        self.goal_focus = Some(actions[next]);
        self.status = format!("Goal: {}", goal_action_label(actions[next]));
    }

    pub(super) fn handle_goal_detail_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => self.close_goal_detail(),
            KeyCode::Up => self.scroll_goal_detail(true),
            KeyCode::Down => self.scroll_goal_detail(false),
            KeyCode::PageUp => {
                self.goal_detail.scroll = self
                    .goal_detail
                    .scroll
                    .saturating_sub(self.goal_detail.page_size.max(1));
            }
            KeyCode::PageDown => {
                self.goal_detail.scroll = self
                    .goal_detail
                    .scroll
                    .saturating_add(self.goal_detail.page_size.max(1))
                    .min(self.goal_detail.max_scroll);
            }
            KeyCode::Home => self.goal_detail.scroll = 0,
            KeyCode::End => self.goal_detail.scroll = self.goal_detail.max_scroll,
            KeyCode::Enter => self.close_goal_detail(),
            _ => {}
        }
    }

    pub(super) fn scroll_goal_detail(&mut self, up: bool) {
        self.goal_detail.scroll = if up {
            self.goal_detail.scroll.saturating_sub(1)
        } else {
            self.goal_detail
                .scroll
                .saturating_add(1)
                .min(self.goal_detail.max_scroll)
        };
    }

    /// Opens the read-only panel on the selected session's deferred tools
    /// prompt, from the expanded tools row's link.
    pub(in crate::ui) fn open_deferred_prompt(&mut self) {
        let Some(session_id) = self.selected.filter(|session_id| {
            self.store
                .sessions
                .get(session_id)
                .and_then(cookie_agent_client_state::rows::deferred_tools_prompt)
                .is_some()
        }) else {
            self.status = "no deferred tools prompt in this session".into();
            return;
        };
        self.goal_detail = GoalDetailState {
            session_id: Some(session_id),
            prompt: true,
            ..Default::default()
        };
        self.modal = Modal::GoalDetail;
    }

    /// Opens the read-only panel on the waiting message `message`, whose
    /// body `finish_queue_item_read` fills in.
    pub(super) fn open_queued_detail(
        &mut self,
        session_id: SessionId,
        message: cookie_agent_protocol::ProducerMessageId,
        title: String,
    ) {
        self.goal_detail = GoalDetailState {
            session_id: Some(session_id),
            queued: Some(QueuedDetail {
                message,
                title,
                body: None,
            }),
            ..Default::default()
        };
        self.modal = Modal::GoalDetail;
    }

    /// `session.queue.read` answered: the open panel shows the body, or
    /// closes when the message no longer waits.
    pub(super) fn finish_queue_item_read(
        &mut self,
        session_id: SessionId,
        message: cookie_agent_protocol::ProducerMessageId,
        result: Result<cookie_agent_protocol::SessionQueueReadResult, String>,
    ) {
        let showing = self.modal == Modal::GoalDetail
            && self.goal_detail.session_id == Some(session_id)
            && self
                .goal_detail
                .queued
                .as_ref()
                .is_some_and(|queued| queued.message == message);
        if !showing {
            return;
        }
        match result {
            Ok(cookie_agent_protocol::SessionQueueReadResult::Read { title, content }) => {
                if let Some(queued) = self.goal_detail.queued.as_mut() {
                    if queued.title.is_empty() {
                        queued.title = title;
                    }
                    queued.body = Some(crate::state::user_content_text(&content));
                }
            }
            Ok(cookie_agent_protocol::SessionQueueReadResult::Gone) => {
                self.close_goal_detail();
                self.status = "that message no longer waits: a run took it".into();
            }
            Err(error) => {
                self.close_goal_detail();
                self.status = format!("could not read the message: {error}");
            }
        }
    }

    /// The deferred tools prompt the panel shows, while it shows one.
    fn detail_prompt(&self) -> Option<String> {
        let session_id = self.goal_detail.session_id?;
        (self.goal_detail.prompt
            && self.modal == Modal::GoalDetail
            && self.selected == Some(session_id))
        .then(|| self.store.sessions.get(&session_id))
        .flatten()
        .and_then(cookie_agent_client_state::rows::deferred_tools_prompt)
    }

    pub(super) fn render_goal_detail(&mut self, frame: &mut ratatui::Frame) {
        let queued = self
            .goal_detail
            .queued
            .as_ref()
            .filter(|_| self.goal_detail.session_id == self.selected)
            .map(|queued| (queued.title.clone(), queued.body.clone()));
        if self.goal_detail.queued.is_some() && queued.is_none() {
            self.close_goal_detail();
            return;
        }
        let prompt = if queued.is_some() {
            None
        } else if self.goal_detail.prompt {
            let Some(prompt) = self.detail_prompt() else {
                self.close_goal_detail();
                return;
            };
            Some(prompt)
        } else {
            None
        };
        let goal = match (&prompt, self.detail_goal().cloned()) {
            _ if queued.is_some() => None,
            (Some(_), _) => None,
            (None, Some(goal)) => Some(goal),
            (None, None) => {
                self.close_goal_detail();
                return;
            }
        };
        let frame_area = frame.area();
        if frame_area.width == 0 || frame_area.height == 0 {
            self.hit_map.goal_close = None;
            return;
        }
        let width = frame_area.width.min(78);
        let height = frame_area.height.min(30);
        let area = Rect::new(
            frame_area.x.saturating_add((frame_area.width - width) / 2),
            frame_area
                .y
                .saturating_add((frame_area.height - height) / 2),
            width,
            height,
        );
        paint_panel(frame, area, &self.theme);
        let inner = Rect::new(
            area.x.saturating_add(1),
            area.y.saturating_add(1),
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        );
        let (mut lines, name) = (
            Vec::new(),
            if queued.is_some() {
                "Waiting message"
            } else if prompt.is_some() {
                "Deferred tools prompt"
            } else {
                "Goal details"
            },
        );
        if let Some((title, body)) = &queued {
            lines.extend(wrapped_line(
                Line::styled(title.clone(), self.theme.heading()),
                inner.width,
            ));
            lines.push(Line::default());
            match body {
                Some(body) => {
                    for line in body.split('\n') {
                        lines.extend(wrapped_line(
                            Line::styled(line.trim_end_matches('\r').to_owned(), self.theme.body()),
                            inner.width,
                        ));
                    }
                }
                None => lines.push(Line::styled("Reading…", self.theme.muted())),
            }
        }
        if let Some(prompt) = &prompt {
            for line in prompt.split('\n') {
                lines.extend(wrapped_line(
                    Line::styled(line.to_owned(), self.theme.body()),
                    inner.width,
                ));
            }
        }
        if let Some(goal) = goal {
            let finished = goal.items.iter().filter(|item| item.finished).count();
            lines = goal
                .objective
                .split('\n')
                .flat_map(|line| {
                    wrapped_line(
                        Line::styled(
                            line.trim_end_matches('\r').to_owned(),
                            self.theme.assistant(),
                        ),
                        inner.width,
                    )
                })
                .collect::<Vec<_>>();
            lines.extend(wrapped_line(
                Line::styled(
                    format!(
                        "status: {} | {finished}/{} finished | read-only",
                        status_name(goal.status),
                        goal.items.len()
                    ),
                    self.theme.internal(),
                ),
                inner.width,
            ));
            lines.push(Line::default());
            if goal.items.is_empty() {
                lines.push(Line::styled("Checklist is empty.", self.theme.muted()));
            } else {
                for (index, item) in goal.items.iter().enumerate() {
                    let marker = if item.finished { "[x]" } else { "[ ]" };
                    for (line_index, line) in item.description.lines().enumerate() {
                        let text = if line_index == 0 {
                            format!("{}. {marker} {line}", index + 1)
                        } else {
                            line.to_owned()
                        };
                        lines.extend(wrapped_line(
                            Line::styled(text, self.theme.body()),
                            inner.width,
                        ));
                    }
                }
            }
        }
        self.goal_detail.page_size = usize::from(inner.height);
        self.goal_detail.max_scroll = lines.len().saturating_sub(self.goal_detail.page_size);
        self.goal_detail.scroll = self.goal_detail.scroll.min(self.goal_detail.max_scroll);
        let visible_start = self
            .goal_detail
            .scroll
            .saturating_add(1)
            .min(lines.len().max(1));
        let visible_end = self
            .goal_detail
            .scroll
            .saturating_add(self.goal_detail.page_size)
            .min(lines.len());
        let title = if area.width < 42 {
            format!("{visible_start}-{visible_end}/{}", lines.len())
        } else {
            format!(
                "{name} | {visible_start}-{visible_end}/{} | Up/Down PgUp/PgDn Home/End",
                lines.len()
            )
        };
        frame.render_widget(
            Paragraph::new(lines)
                .scroll((self.goal_detail.scroll.min(usize::from(u16::MAX)) as u16, 0))
                .block(
                    crate::ui::panel_block()
                        .border_style(self.theme.panel_border())
                        .title(crate::ui::panel_title(Span::styled(
                            truncate_with_ellipsis(
                                &title,
                                usize::from(area.width.saturating_sub(2)),
                            ),
                            self.theme.heading(),
                        )))
                        .title_bottom(crate::ui::panel_title(
                            Line::from(Span::styled(
                                truncate_with_ellipsis(
                                    "Enter/Esc: close",
                                    usize::from(area.width.saturating_sub(2)),
                                ),
                                self.theme.internal(),
                            ))
                            .right_aligned(),
                        )),
                ),
            area,
        );
        let close_width = "Enter/Esc: close"
            .len()
            .min(usize::from(area.width.saturating_sub(2))) as u16;
        self.hit_map.goal_close = (close_width > 0).then(|| {
            Rect::new(
                area.right().saturating_sub(1).saturating_sub(close_width),
                area.bottom().saturating_sub(1),
                close_width,
                1,
            )
        });
    }

    fn projected_goal(&self) -> Option<&GoalState> {
        self.selected
            .filter(|_| self.watching_root_session())
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .and_then(|state| state.goal.as_ref())
    }

    fn detail_goal(&self) -> Option<&GoalState> {
        let session_id = self.goal_detail.session_id?;
        (self.modal == Modal::GoalDetail && self.selected == Some(session_id))
            .then(|| self.projected_goal())
            .flatten()
    }

    fn allowed_goal_actions(&self) -> Vec<GoalBarAction> {
        let Some(goal) = self.projected_goal() else {
            return Vec::new();
        };
        let mut actions = vec![GoalBarAction::Details];
        if self
            .selected
            .is_some_and(|session_id| self.read_only_sessions.contains(&session_id))
        {
            return actions;
        }
        match goal.status {
            GoalStatus::Active => actions.extend([GoalBarAction::Pause, GoalBarAction::Cancel]),
            GoalStatus::Paused => actions.extend([GoalBarAction::Resume, GoalBarAction::Cancel]),
            GoalStatus::Completed | GoalStatus::Cancelled => {}
        }
        actions
    }

    fn close_goal_detail(&mut self) {
        self.modal = Modal::None;
        self.goal_detail = GoalDetailState::default();
        self.hit_map.goal_close = None;
    }

    fn push_goal_notice(&mut self, session_id: SessionId, notice: String) {
        let notices = self.goal_notices.entry(session_id).or_default();
        notices.push(notice);
        if notices.len() > MAX_TRANSIENT_NOTICES {
            notices.drain(..notices.len() - MAX_TRANSIENT_NOTICES);
        }
    }

    pub(super) fn notify_goal_completed(
        &mut self,
        session_id: SessionId,
        goal_id: cookie_agent_protocol::GoalId,
        revision: u64,
    ) {
        if let Some(goal) = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.goal.as_ref())
            .filter(|goal| {
                goal.status == GoalStatus::Completed
                    && goal.goal_id == goal_id
                    && goal.revision == revision
            })
        {
            let notice = format!("Goal completed: {}", goal.objective);
            if self.selected == Some(session_id) {
                self.status = notice;
            } else {
                self.push_goal_notice(session_id, notice);
            }
        }
    }
}

fn status_name(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "active",
        GoalStatus::Paused => "paused",
        GoalStatus::Completed => "completed",
        GoalStatus::Cancelled => "cancelled",
    }
}

pub(super) fn goal_action_label(action: GoalBarAction) -> &'static str {
    match action {
        GoalBarAction::Details => "Details",
        GoalBarAction::Pause => "Pause",
        GoalBarAction::Resume => "Resume",
        GoalBarAction::Cancel => "Cancel",
    }
}

fn single_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn action_style(theme: &crate::theme::Theme, focused: bool) -> Style {
    if focused {
        theme.selected()
    } else {
        theme.link()
    }
}

fn bar_controls(actions: &[GoalBarAction], width: u16) -> Vec<(GoalBarAction, &'static str)> {
    let lifecycle = actions
        .iter()
        .copied()
        .filter(|action| *action != GoalBarAction::Details)
        .collect::<Vec<_>>();
    if lifecycle.is_empty() {
        return Vec::new();
    }
    let full = lifecycle
        .iter()
        .map(|action| {
            let label = match action {
                GoalBarAction::Pause => " [Pause]",
                GoalBarAction::Resume => " [Resume]",
                GoalBarAction::Cancel => " [Cancel]",
                GoalBarAction::Details => unreachable!(),
            };
            (*action, label)
        })
        .collect::<Vec<_>>();
    let full_width = full
        .iter()
        .map(|(_, label)| UnicodeWidthStr::width(*label))
        .sum::<usize>();
    if usize::from(width) >= full_width.saturating_add(8) {
        return full;
    }
    if width >= 7 {
        return lifecycle
            .into_iter()
            .map(|action| {
                let label = match action {
                    GoalBarAction::Pause => " ||",
                    GoalBarAction::Resume => " >",
                    GoalBarAction::Cancel => " x",
                    GoalBarAction::Details => unreachable!(),
                };
                (action, label)
            })
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests;
