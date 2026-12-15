//! User-owned goal commands, persistent summary bar, and read-only details.

use cookie_agent_client_state::activity::goal_waiting;
use cookie_agent_client_state::rows::{goal_bar_shows, goal_elapsed, goal_status_label};
use cookie_agent_protocol::{
    GoalLifecycleAction, GoalState, GoalStatus, SessionGoalGetParams, SessionGoalLifecycleParams,
    SessionGoalSetParams, SessionId,
};
use crossterm::event::{KeyCode, KeyEvent};
use jiff::Timestamp;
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
use crate::theme::Theme;
use crate::ui::goal::{goal_progress, reason_heading, requirement_display};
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
        if self.read_only_sessions.contains_key(&session_id) {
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
                |goal| format!("goal {}", goal_status_label(goal.status)),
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
        let Some(goal) = self
            .projected_goal()
            .filter(|goal| goal_bar_shows(goal.status))
        else {
            self.goal_focus = None;
            return;
        };
        if area.is_empty() {
            return;
        }

        let actions = self.allowed_goal_actions();
        let display = self.goal_display(goal.status);
        let elapsed = goal_elapsed(goal, Timestamp::now());
        let progress = goal_progress(goal);
        let controls = bar_controls(&actions, area.width, display.label(), progress, &elapsed);
        let controls_width = controls.iter().map(|(_, label)| label.len()).sum::<usize>();
        let details_width = usize::from(area.width).saturating_sub(controls_width);
        let subject = match display {
            GoalDisplay::Waiting => self.goal_wait_subject(),
            GoalDisplay::Status(GoalStatus::Blocked) => {
                single_line(goal.reason.as_deref().unwrap_or(&goal.objective))
            }
            _ => single_line(&goal.objective),
        };
        let mut spans = goal_summary_spans(
            display,
            &subject,
            progress,
            &elapsed,
            details_width,
            &self.theme,
        );
        if self
            .goal_focus
            .is_some_and(|focused| !actions.contains(&focused))
        {
            self.goal_focus = Some(GoalBarAction::Details);
        }
        if self.goal_focus == Some(GoalBarAction::Details) {
            for span in &mut spans {
                span.style = span.style.patch(self.theme.block_hover());
            }
        }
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
        if self.read_only_sessions.contains_key(&session_id) {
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
        if !lifecycle_actions(goal.status).contains(&action) {
            self.status = format!(
                "{} is unavailable while the goal is {}",
                goal_action_label(action).to_ascii_lowercase(),
                goal_status_label(goal.status)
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
                self.show_error(format!("could not read the message: {error}"));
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
        let padding = if goal.is_some() && width >= 24 { 2 } else { 1 };
        let content_width = width.saturating_sub(padding * 2);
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
                content_width,
            ));
            lines.push(Line::default());
            match body {
                Some(body) => {
                    for line in body.split('\n') {
                        lines.extend(wrapped_line(
                            Line::styled(line.trim_end_matches('\r').to_owned(), self.theme.body()),
                            content_width,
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
                    content_width,
                ));
            }
        }
        let is_goal = goal.is_some();
        if let Some(goal) = goal {
            let display = self.goal_display(goal.status);
            let waiting = (display == GoalDisplay::Waiting)
                .then(|| format!("Waiting for: {}", self.goal_wait_subject()));
            lines = goal_detail_lines(&goal, display, waiting, content_width, &self.theme);
        }
        let height = if is_goal {
            frame_area
                .height
                .min(30)
                .min(u16::try_from(lines.len().saturating_add(2)).unwrap_or(u16::MAX))
        } else {
            frame_area.height.min(30)
        };
        let area = Rect::new(
            frame_area.x.saturating_add((frame_area.width - width) / 2),
            frame_area
                .y
                .saturating_add((frame_area.height - height) / 2),
            width,
            height,
        );
        paint_panel(frame, area, &self.theme);
        let content = Rect::new(
            area.x.saturating_add(padding.min(area.width)),
            area.y.saturating_add(1),
            content_width,
            area.height.saturating_sub(2),
        );
        self.goal_detail.page_size = usize::from(content.height);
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
        let title = if is_goal {
            if self.goal_detail.max_scroll > 0 {
                format!("{name} · {visible_start}-{visible_end}/{}", lines.len())
            } else {
                name.to_owned()
            }
        } else if area.width < 42 {
            format!("{visible_start}-{visible_end}/{}", lines.len())
        } else {
            format!(
                "{name} | {visible_start}-{visible_end}/{} | Up/Down PgUp/PgDn Home/End",
                lines.len()
            )
        };
        let border_width = usize::from(area.width.saturating_sub(2));
        let close = truncate_with_ellipsis("Enter/Esc: close", border_width);
        let close_width = UnicodeWidthStr::width(close.as_str()) as u16;
        let close_pad = if usize::from(close_width) + 2 <= border_width {
            1
        } else {
            0
        };
        frame.render_widget(
            crate::ui::panel_block()
                .border_style(self.theme.panel_border())
                .title(crate::ui::fitted_panel_title(
                    Line::styled(
                        truncate_with_ellipsis(&title, border_width),
                        self.theme.heading(),
                    ),
                    area.width,
                ))
                .title_bottom(crate::ui::fitted_panel_title(
                    Line::styled(close, self.theme.internal()).right_aligned(),
                    area.width,
                )),
            area,
        );
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(self.goal_detail.scroll)
                    .take(self.goal_detail.page_size)
                    .collect::<Vec<_>>(),
            ),
            content,
        );
        self.hit_map.goal_close = (close_width > 0).then(|| {
            Rect::new(
                area.right().saturating_sub(1 + close_pad + close_width),
                area.bottom().saturating_sub(1),
                close_width,
                1,
            )
        });
    }

    /// Elapsed text changes on the existing wall-clock redraw hook, not on a
    /// goal timer. A retired goal only needs this while its details are open.
    pub(super) fn goal_clock_label(&self) -> Option<String> {
        self.detail_goal()
            .or_else(|| {
                self.projected_goal()
                    .filter(|goal| goal_bar_shows(goal.status))
            })
            .map(|goal| goal_elapsed(goal, Timestamp::now()))
    }

    fn goal_display(&self, status: GoalStatus) -> GoalDisplay {
        if status == GoalStatus::Active
            && self.selected_active_run().is_none()
            && self
                .selected_session_meta()
                .and_then(goal_waiting)
                .is_some()
        {
            GoalDisplay::Waiting
        } else {
            GoalDisplay::Status(status)
        }
    }

    fn goal_wait_subject(&self) -> String {
        match self.background_calls() {
            [call] => single_line(call.display.as_deref().unwrap_or(&call.tool)),
            _ => self
                .selected_session_meta()
                .and_then(goal_waiting)
                .unwrap_or_else(|| "background work".into()),
        }
    }

    pub(super) fn projected_goal(&self) -> Option<&GoalState> {
        self.viewed_session()
            .filter(|_| self.watching_root_session())
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .and_then(|state| state.goal.as_ref())
    }

    fn detail_goal(&self) -> Option<&GoalState> {
        let session_id = self.goal_detail.session_id?;
        (self.modal == Modal::GoalDetail
            && !self.goal_detail.prompt
            && self.goal_detail.queued.is_none()
            && self.selected == Some(session_id))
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
            .is_some_and(|session_id| self.read_only_sessions.contains_key(&session_id))
        {
            return actions;
        }
        actions.extend_from_slice(lifecycle_actions(goal.status));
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

    pub(super) fn notify_goal_outcome(
        &mut self,
        session_id: SessionId,
        goal_id: cookie_agent_protocol::GoalId,
        revision: u64,
        status: GoalStatus,
    ) {
        if let Some(goal) = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.goal.as_ref())
            .filter(|goal| {
                goal.status == status && goal.goal_id == goal_id && goal.revision == revision
            })
        {
            let subject = goal.reason.as_deref().unwrap_or(&goal.objective);
            let notice = format!(
                "Goal {}: {}",
                goal_status_label(status),
                single_line(subject)
            );
            if self.selected == Some(session_id) {
                self.status = notice;
            } else {
                self.push_goal_notice(session_id, notice);
            }
        }
    }
}

fn lifecycle_actions(status: GoalStatus) -> &'static [GoalBarAction] {
    use GoalBarAction::{Cancel, Pause, Resume};
    match status {
        GoalStatus::Active => &[Pause, Cancel],
        GoalStatus::Paused | GoalStatus::Blocked => &[Resume, Cancel],
        GoalStatus::Completed | GoalStatus::Cancelled => &[],
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GoalDisplay {
    Status(GoalStatus),
    Waiting,
}

impl GoalDisplay {
    fn label(self) -> &'static str {
        match self {
            Self::Status(GoalStatus::Active) => "Active",
            Self::Status(GoalStatus::Paused) => "Paused",
            Self::Status(GoalStatus::Blocked) => "Blocked",
            Self::Status(GoalStatus::Completed) => "Completed",
            Self::Status(GoalStatus::Cancelled) => "Cancelled",
            Self::Waiting => "Waiting",
        }
    }

    fn mark(self) -> &'static str {
        match self {
            Self::Status(GoalStatus::Active) => "◎ ",
            Self::Status(GoalStatus::Paused) => "Ⅱ ",
            Self::Status(GoalStatus::Blocked) => "! ",
            Self::Status(GoalStatus::Completed) => "✓ ",
            Self::Status(GoalStatus::Cancelled) => "× ",
            Self::Waiting => "◷ ",
        }
    }

    fn style(self, theme: &Theme) -> Style {
        match self {
            Self::Status(GoalStatus::Active) => theme.accent(),
            Self::Status(GoalStatus::Paused | GoalStatus::Cancelled) => theme.internal(),
            Self::Status(GoalStatus::Blocked) => theme.warning(),
            Self::Status(GoalStatus::Completed) => theme.tool_success(),
            Self::Waiting => theme.link(),
        }
        .add_modifier(ratatui::style::Modifier::BOLD)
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

/// Try full controls only with room for a useful subject. At narrower widths
/// trade labels for shortcuts, and finally keep just status and controls.
fn bar_controls(
    actions: &[GoalBarAction],
    width: u16,
    status: &str,
    progress: Option<(usize, usize)>,
    elapsed: &str,
) -> Vec<(GoalBarAction, &'static str)> {
    let width = usize::from(width);
    let controls = |labels: [&'static str; 3]| {
        actions
            .iter()
            .filter_map(|action| {
                let label = match action {
                    GoalBarAction::Pause => labels[0],
                    GoalBarAction::Resume => labels[1],
                    GoalBarAction::Cancel => labels[2],
                    GoalBarAction::Details => return None,
                };
                Some((*action, label))
            })
            .collect::<Vec<_>>()
    };
    let compact_meta = goal_bar_metadata(progress, elapsed, false);
    [
        (
            [" [Pause]", " [Resume]", " [Cancel]"],
            status.len() + UnicodeWidthStr::width(compact_meta.as_str()) + 12,
        ),
        ([" [P]", " [R]", " [C]"], status.len() + 4),
        ([" P", " R", " C"], status.len()),
        (["P", "R", "C"], status.len()),
        // At the physical minimum there is not room for the whole status.
        (["P", "R", "C"], 1),
    ]
    .into_iter()
    .find_map(|(labels, reserve)| {
        let controls = controls(labels);
        (width >= reserve + controls.iter().map(|(_, label)| label.len()).sum::<usize>())
            .then_some(controls)
    })
    .unwrap_or_default()
}

fn goal_bar_metadata(progress: Option<(usize, usize)>, elapsed: &str, full: bool) -> String {
    match progress {
        Some((met, total)) if full => format!("  {met}/{total} met · {elapsed}"),
        Some((met, total)) => format!(" {met}/{total}·{elapsed}"),
        None => format!("  {elapsed}"),
    }
}

fn goal_summary_spans(
    display: GoalDisplay,
    subject: &str,
    progress: Option<(usize, usize)>,
    elapsed: &str,
    width: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let label = display.label();
    let label_width = label.len();
    let available = width.saturating_sub(label_width);
    let full = goal_bar_metadata(progress, elapsed, true);
    let compact = goal_bar_metadata(progress, elapsed, false);
    let time_only = goal_bar_metadata(None, elapsed, false);
    let subject_width = UnicodeWidthStr::width(subject);
    let subject_reserve = 1 + subject_width.min(8);
    let meta = if UnicodeWidthStr::width(full.as_str()) + subject_reserve <= available {
        Some(full)
    } else {
        [compact, time_only]
            .into_iter()
            .find(|meta| UnicodeWidthStr::width(meta.as_str()) <= available)
    };
    let meta_width = meta
        .as_ref()
        .map_or(0, |meta| UnicodeWidthStr::width(meta.as_str()));
    let mut subject_room = available - meta_width;
    let mark = display.mark();
    let mark_width = UnicodeWidthStr::width(mark);
    let badge = if subject_room >= mark_width + subject_reserve {
        subject_room -= mark_width;
        format!("{mark}{label}")
    } else if width < label_width {
        label[..width].to_owned()
    } else {
        label.to_owned()
    };
    let mut text = if subject_room > 1 {
        format!(" {}", truncate_with_ellipsis(subject, subject_room - 1))
    } else {
        String::new()
    };
    text.push_str(&" ".repeat(subject_room.saturating_sub(UnicodeWidthStr::width(text.as_str()))));
    vec![
        Span::styled(badge, display.style(theme)),
        Span::styled(text, theme.assistant()),
        Span::styled(meta.unwrap_or_default(), theme.internal()),
    ]
}

fn goal_detail_lines(
    goal: &GoalState,
    display: GoalDisplay,
    waiting: Option<String>,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = wrapped_line(
        Line::from(vec![
            Span::styled(
                format!("{}{}", display.mark(), display.label()),
                display.style(theme),
            ),
            Span::styled(
                format!(" · {} elapsed", goal_elapsed(goal, Timestamp::now())),
                theme.internal(),
            ),
        ]),
        width,
    );
    lines.extend(wrapped_text(&goal.objective, width, theme.heading()));
    if let Some(waiting) = waiting {
        lines.push(Line::default());
        lines.extend(wrapped_text(&waiting, width, display.style(theme)));
    }
    if let Some(reason) = goal.reason.as_deref() {
        lines.push(Line::default());
        lines.extend(wrapped_text(reason_heading(goal), width, theme.heading()));
        lines.extend(wrapped_text(reason, width, theme.body()));
    }
    lines.push(Line::default());
    if let Some((met, total)) = goal_progress(goal) {
        lines.extend(wrapped_line(
            Line::from(vec![
                Span::styled("Requirements", theme.heading()),
                Span::styled(format!(" · {met} of {total} met"), theme.internal()),
            ]),
            width,
        ));
        for item in &goal.requirements {
            let (marker, label, status_style) = requirement_display(item.status, theme);
            if width < 8 {
                lines.extend(wrapped_text(
                    &format!("{marker} {}", item.description),
                    width,
                    theme.body(),
                ));
                continue;
            }
            let mut description =
                wrapped_text(&item.description, width - 4, theme.body()).peekable();
            let mut first = true;
            while let Some(text) = description.next() {
                let mut row = Line::from(vec![if first {
                    Span::styled(format!("{marker} "), status_style)
                } else {
                    Span::raw("    ")
                }]);
                row.spans.extend(text.spans);
                if first
                    && description.peek().is_none()
                    && row.width() + 2 + label.len() <= usize::from(width)
                {
                    row.spans.push(Span::raw(
                        " ".repeat(usize::from(width) - row.width() - label.len()),
                    ));
                    row.spans.push(Span::styled(label, status_style));
                }
                lines.push(row);
                first = false;
            }
        }
    } else {
        let empty = if goal_bar_shows(goal.status) {
            "No requirements yet"
        } else {
            "No requirements"
        };
        lines.extend(wrapped_text(empty, width, theme.muted()));
    }
    lines
}

fn wrapped_text(value: &str, width: u16, style: Style) -> impl Iterator<Item = Line<'static>> + '_ {
    value.split('\n').flat_map(move |text| {
        wrapped_line(
            Line::styled(text.trim_end_matches('\r').to_owned(), style),
            width,
        )
    })
}

#[cfg(test)]
mod tests;
