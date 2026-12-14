use cookie_agent_client_state::{
    format::{format_cost, format_count},
    usage::{CacheHit, models_by_cost},
};
use cookie_agent_protocol::{
    McpServerDefinition, McpServerInfo, McpServerScope, McpServerState, ModelUsageRollup,
    PermissionAction, RuntimeId, SessionUsageResult, UsageRollup,
};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::{
        List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
    },
};

use crate::theme::Theme;

use super::{
    app::{paint_panel, truncate_with_ellipsis},
    input::InputState,
};

use cookie_agent_client_state::mcp::{
    McpFields, edit_refusal, new_definition, runtime_label, server_definition_display,
    server_tool_names, sort_servers, source_label, state_label as mcp_state_label,
};
pub(super) use cookie_agent_client_state::mcp::{
    McpTransport, PersistChoice, is_global, mutation_runtime,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum McpFormFocus {
    Name,
    Transport,
    Endpoint,
    Extras,
    Environment,
    Cwd,
    IncludeTools,
    ExcludeTools,
    AlwaysLoadTools,
    AlwaysLoad,
    Instructions,
    Enabled,
    Persist,
    Submit,
}

pub(super) struct McpForm {
    pub(super) editing: bool,
    pub(super) original_name: Option<String>,
    pub(super) name: InputState,
    pub(super) transport: McpTransport,
    pub(super) endpoint: InputState,
    pub(super) extras: InputState,
    pub(super) environment: InputState,
    pub(super) cwd: InputState,
    pub(super) include_tools: InputState,
    pub(super) exclude_tools: InputState,
    pub(super) always_load_tools: InputState,
    pub(super) always_load: bool,
    pub(super) instructions: bool,
    pub(super) enabled: bool,
    pub(super) persist: PersistChoice,
    /// The runtime other than `global` whose table holds the server; `None`
    /// for `global`'s.
    pub(super) runtime: Option<RuntimeId>,
    /// A runtime server's one copy for the runtime, shared by its
    /// workspaces, rather than one per workspace.
    pub(super) shared: bool,
    pub(super) focus: McpFormFocus,
    base: McpServerDefinition,
}

impl McpForm {
    /// A new server of `runtime`, `global` when `None`.
    pub(super) fn add(runtime: Option<RuntimeId>) -> Self {
        Self {
            runtime: runtime.filter(|runtime| runtime.as_str() != RuntimeId::GLOBAL),
            shared: false,
            editing: false,
            original_name: None,
            name: InputState::default(),
            transport: McpTransport::Stdio,
            endpoint: InputState::default(),
            extras: json_input("[]"),
            environment: json_input("{}"),
            cwd: InputState::default(),
            include_tools: InputState::default(),
            exclude_tools: InputState::default(),
            always_load_tools: InputState::default(),
            always_load: false,
            instructions: true,
            enabled: true,
            persist: PersistChoice::Runtime,
            focus: McpFormFocus::Name,
            base: new_definition(),
        }
    }

    pub(super) fn edit(server: &McpServerInfo) -> Self {
        let fields = McpFields::edit(server);
        Self {
            runtime: mutation_runtime(server),
            shared: server.definition.scope == Some(McpServerScope::Runtime),
            editing: true,
            original_name: Some(server.name.clone()),
            name: json_input(&fields.name),
            transport: fields.transport,
            endpoint: json_input(&fields.endpoint),
            extras: json_input(&fields.extras),
            environment: json_input(&fields.environment),
            cwd: json_input(&fields.cwd),
            include_tools: json_input(&fields.include_tools),
            exclude_tools: json_input(&fields.exclude_tools),
            always_load_tools: json_input(&fields.always_load_tools),
            always_load: fields.always_load,
            instructions: fields.instructions,
            enabled: fields.enabled,
            persist: PersistChoice::Runtime,
            focus: McpFormFocus::Name,
            base: server.definition.clone(),
        }
    }

    pub(super) fn move_focus(&mut self, backward: bool) {
        const STDIO_FIELDS: [McpFormFocus; 14] = [
            McpFormFocus::Name,
            McpFormFocus::Transport,
            McpFormFocus::Endpoint,
            McpFormFocus::Extras,
            McpFormFocus::Environment,
            McpFormFocus::Cwd,
            McpFormFocus::IncludeTools,
            McpFormFocus::ExcludeTools,
            McpFormFocus::AlwaysLoadTools,
            McpFormFocus::AlwaysLoad,
            McpFormFocus::Instructions,
            McpFormFocus::Enabled,
            McpFormFocus::Persist,
            McpFormFocus::Submit,
        ];
        const HTTP_FIELDS: [McpFormFocus; 12] = [
            McpFormFocus::Name,
            McpFormFocus::Transport,
            McpFormFocus::Endpoint,
            McpFormFocus::Extras,
            McpFormFocus::IncludeTools,
            McpFormFocus::ExcludeTools,
            McpFormFocus::AlwaysLoadTools,
            McpFormFocus::AlwaysLoad,
            McpFormFocus::Instructions,
            McpFormFocus::Enabled,
            McpFormFocus::Persist,
            McpFormFocus::Submit,
        ];
        let fields: &[McpFormFocus] = match self.transport {
            McpTransport::Stdio => &STDIO_FIELDS,
            McpTransport::Http => &HTTP_FIELDS,
        };
        let index = fields
            .iter()
            .position(|field| *field == self.focus)
            .unwrap_or(0);
        self.focus = fields[if backward {
            (index + fields.len() - 1) % fields.len()
        } else {
            (index + 1) % fields.len()
        }];
    }

    pub(super) fn cycle_choice(&mut self) {
        match self.focus {
            McpFormFocus::Transport => {
                self.transport = match self.transport {
                    McpTransport::Stdio => McpTransport::Http,
                    McpTransport::Http => McpTransport::Stdio,
                };
                self.extras.set_buffer(match self.transport {
                    McpTransport::Stdio => "[]".into(),
                    McpTransport::Http => "{}".into(),
                });
            }
            McpFormFocus::Enabled => self.enabled = !self.enabled,
            McpFormFocus::AlwaysLoad => self.always_load = !self.always_load,
            McpFormFocus::Instructions => self.instructions = !self.instructions,
            // A runtime's server is in its table already; the row says how
            // many copies run instead.
            McpFormFocus::Persist if self.runtime.is_some() => self.shared = !self.shared,
            McpFormFocus::Persist => {
                self.persist = match self.persist {
                    PersistChoice::Runtime => PersistChoice::User,
                    PersistChoice::User => PersistChoice::Runtime,
                }
            }
            _ => {}
        }
    }

    pub(super) fn focused_input(&mut self) -> Option<&mut InputState> {
        match self.focus {
            McpFormFocus::Name => Some(&mut self.name),
            McpFormFocus::Endpoint => Some(&mut self.endpoint),
            McpFormFocus::Extras => Some(&mut self.extras),
            McpFormFocus::Environment => Some(&mut self.environment),
            McpFormFocus::Cwd => Some(&mut self.cwd),
            McpFormFocus::IncludeTools => Some(&mut self.include_tools),
            McpFormFocus::ExcludeTools => Some(&mut self.exclude_tools),
            McpFormFocus::AlwaysLoadTools => Some(&mut self.always_load_tools),
            _ => None,
        }
    }

    pub(super) fn definition(&self) -> Result<(String, McpServerDefinition), String> {
        McpFields {
            name: self.name.as_str().to_owned(),
            transport: self.transport,
            endpoint: self.endpoint.as_str().to_owned(),
            extras: self.extras.as_str().to_owned(),
            environment: self.environment.as_str().to_owned(),
            cwd: self.cwd.as_str().to_owned(),
            enabled: self.enabled,
            include_tools: self.include_tools.as_str().to_owned(),
            exclude_tools: self.exclude_tools.as_str().to_owned(),
            always_load: self.always_load,
            always_load_tools: self.always_load_tools.as_str().to_owned(),
            instructions: self.instructions,
        }
        .definition(&self.base)
        .map(|(name, mut definition)| {
            if self.runtime.is_some() {
                definition.scope = Some(if self.shared {
                    McpServerScope::Runtime
                } else {
                    McpServerScope::Workspace
                });
            }
            (name, definition)
        })
    }
}

fn json_input(value: &str) -> InputState {
    let mut input = InputState::default();
    input.set_buffer(value.to_owned());
    input
}

#[derive(Default)]
pub(super) struct McpPanel {
    /// The runtime the panel shows, opened from the machines view; every
    /// runtime's servers when `None`.
    pub(super) runtime: Option<RuntimeId>,
    /// The selected tool of the selected server's tool list, while it is
    /// open.
    pub(super) tools: Option<usize>,
    pub(super) servers: Vec<McpServerInfo>,
    pub(super) selection: ListState,
    pub(super) form: Option<McpForm>,
    pub(super) refresh: crate::ui::app::ListingRefresh,
    pub(super) auth: Option<McpAuthView>,
    /// The loopback listener waiting for the browser's OAuth redirect; it
    /// stops when the wait ends.
    pub(super) auth_listener: Option<AuthListener>,
}

pub(super) struct McpAuthView {
    pub(super) server: String,
    pub(super) authorization_url: String,
}

pub(super) struct AuthListener(pub(super) tokio::task::AbortHandle);

impl Drop for AuthListener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl McpPanel {
    pub(super) fn install(&mut self, mut servers: Vec<McpServerInfo>) {
        if let Some(runtime) = &self.runtime {
            servers.retain(|server| server.runtime_id == *runtime);
        }
        sort_servers(&mut servers);
        self.servers = servers;
        if self.auth.as_ref().is_some_and(|auth| {
            !self.servers.iter().any(|server| {
                server.name == auth.server
                    && server.state == McpServerState::NeedsAuth
                    && server.auth_in_progress == Some(true)
            })
        }) {
            self.clear_auth();
        }
        self.clamp();
    }

    /// The selected server's tools, by its own names, each with whether
    /// its filters left it out: offered ones first.
    pub(super) fn selected_tools(&self) -> Vec<(String, bool)> {
        self.selected().map_or_else(Vec::new, |server| {
            let (offered, left_out) = server_tool_names(server);
            offered
                .into_iter()
                .map(|name| (name.to_owned(), false))
                .chain(left_out.into_iter().map(|name| (name.to_owned(), true)))
                .collect()
        })
    }

    /// The selected server, when `mcp.server.*` can edit it: any but one an
    /// older dial-in runtime defines on its own machine.
    pub(super) fn selected_editable(&self) -> Result<Option<&McpServerInfo>, String> {
        match self.selected() {
            Some(server) => match edit_refusal(server) {
                Some(refusal) => Err(refusal),
                None => Ok(Some(server)),
            },
            None => Ok(None),
        }
    }

    pub(super) fn clear_auth(&mut self) {
        self.auth = None;
        self.auth_listener = None;
    }

    pub(super) fn selected(&self) -> Option<&McpServerInfo> {
        self.selection
            .selected()
            .and_then(|index| self.servers.get(index))
    }

    pub(super) fn clamp(&mut self) {
        self.selection.select((!self.servers.is_empty()).then(|| {
            self.selection
                .selected()
                .unwrap_or(0)
                .min(self.servers.len() - 1)
        }));
    }
}

#[derive(Default)]
pub(super) struct UsagePanel {
    pub(super) session: Option<SessionUsageResult>,
    pub(super) tree: Option<SessionUsageResult>,
    pub(super) tree_corrupt: bool,
    pub(super) loading: bool,
    pub(super) scroll: u16,
    max_scroll: u16,
    page_size: u16,
    /// The prompt cache's lines, as the status line's tooltip-less part
    /// would say them; empty without a cache clock.
    pub(super) cache: Vec<String>,
    /// The session's ID and, for a subagent, its handle, at the top.
    pub(super) ids: Vec<String>,
}

impl UsagePanel {
    pub(super) fn begin_load(&mut self) {
        self.session = None;
        self.tree = None;
        self.tree_corrupt = false;
        self.loading = true;
        self.scroll = 0;
        self.max_scroll = 0;
    }

    pub(super) fn scroll_up(&mut self, lines: u16) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    pub(super) fn scroll_down(&mut self, lines: u16) {
        self.scroll = self.scroll.saturating_add(lines).min(self.max_scroll);
    }

    pub(super) fn page_up(&mut self) {
        self.scroll_up(self.page_size.max(1));
    }

    pub(super) fn page_down(&mut self) {
        self.scroll_down(self.page_size.max(1));
    }
}

/// The third-party notices the release ships, generated by
/// `scripts/third-party-notices.py`.
const THIRD_PARTY_NOTICES: &str = include_str!("../../../../THIRD-PARTY-NOTICES.txt");

/// A status message kept for `/messages`: when it showed, what it said,
/// and whether it was an error.
#[derive(Clone, Debug)]
pub(super) struct LoggedMessage {
    pub(super) at: String,
    pub(super) text: String,
    pub(super) error: bool,
}

/// `/about`: this TUI's version and protocol, cookie's license, and the
/// third-party notices, scrolled like the usage view. `/messages` shows the
/// recent status messages in the same scrolling page.
#[derive(Default)]
pub(super) struct AboutPanel {
    /// The status messages `/messages` opened the page on, oldest first;
    /// `None` shows the about page.
    messages: Option<Vec<LoggedMessage>>,
    pub(super) scroll: u16,
    max_scroll: u16,
    page_size: u16,
    /// The panel's lines wrapped to the width they were last drawn at.
    wrapped: Option<(usize, Vec<Line<'static>>)>,
}

impl AboutPanel {
    pub(super) fn scroll_up(&mut self, lines: u16) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    pub(super) fn scroll_down(&mut self, lines: u16) {
        self.scroll = self.scroll.saturating_add(lines).min(self.max_scroll);
    }

    pub(super) fn page_up(&mut self) {
        self.scroll_up(self.page_size.max(1));
    }

    pub(super) fn page_down(&mut self) {
        self.scroll_down(self.page_size.max(1));
    }

    /// Shows the about page from its top.
    pub(super) fn show_about(&mut self) {
        self.messages = None;
        self.wrapped = None;
        self.scroll = 0;
    }

    /// Shows `messages`, oldest first, scrolled to the newest.
    pub(super) fn show_messages(&mut self, messages: Vec<LoggedMessage>) {
        self.messages = Some(messages);
        self.wrapped = None;
        self.scroll = u16::MAX;
    }

    #[cfg(test)]
    pub(super) fn shown_messages(&self) -> Option<&[LoggedMessage]> {
        self.messages.as_deref()
    }

    fn lines(&mut self, width: usize, theme: &Theme) -> &[Line<'static>] {
        if self.wrapped.as_ref().is_none_or(|(at, _)| *at != width) {
            let lines = match &self.messages {
                Some(messages) => message_lines(messages, width, theme),
                None => about_lines(width, theme),
            };
            self.wrapped = Some((width, lines));
        }
        self.wrapped
            .as_ref()
            .map_or(&[], |(_, lines)| lines.as_slice())
    }
}

fn about_lines(width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let header = [
        ("Versions", theme.heading()),
        (
            &*format!("cookie {} (TUI)", env!("CARGO_PKG_VERSION")),
            theme.body(),
        ),
        (
            &*format!(
                "client protocol {}",
                cookie_agent_protocol::CLIENT_PROTOCOL_VERSION
            ),
            theme.body(),
        ),
        ("", theme.body()),
        ("License", theme.heading()),
        (
            "cookie is under the Cookie Agent License 1.0 (LICENSE).",
            theme.body(),
        ),
        ("", theme.body()),
    ];
    let mut lines = Vec::new();
    let notices = THIRD_PARTY_NOTICES.lines().map(|text| (text, theme.body()));
    for (text, style) in header.into_iter().chain(notices) {
        if text.is_empty() {
            lines.push(Line::default());
            continue;
        }
        for row in crate::markdown::wrap_code_spans(
            vec![Span::styled(text.to_owned(), style)],
            width,
            width,
        ) {
            lines.push(Line::from(row));
        }
    }
    lines
}

fn message_lines(messages: &[LoggedMessage], width: usize, theme: &Theme) -> Vec<Line<'static>> {
    if messages.is_empty() {
        return vec![Line::from(Span::styled(
            "No status messages yet.",
            theme.muted(),
        ))];
    }
    let mut lines = Vec::new();
    for message in messages {
        let style = if message.error {
            theme.error()
        } else {
            theme.body()
        };
        let stamp = format!("{}  ", message.at);
        let indent = unicode_width::UnicodeWidthStr::width(stamp.as_str());
        let rows = crate::markdown::wrap_code_spans(
            vec![Span::styled(message.text.clone(), style)],
            width.saturating_sub(indent).max(1),
            width.saturating_sub(indent).max(1),
        );
        for (index, row) in rows.into_iter().enumerate() {
            let lead = if index == 0 {
                Span::styled(stamp.clone(), theme.muted())
            } else {
                Span::raw(" ".repeat(indent))
            };
            let mut spans = vec![lead];
            spans.extend(row);
            lines.push(Line::from(spans));
        }
    }
    lines
}

pub(super) fn render_about(frame: &mut Frame, area: Rect, panel: &mut AboutPanel, theme: &Theme) {
    paint_panel(frame, area, theme);
    let title = if panel.messages.is_some() {
        "Messages"
    } else {
        "About"
    };
    let block = crate::ui::panel_block()
        .border_style(theme.panel_border())
        .title(crate::ui::panel_title(Line::from(Span::styled(
            title,
            theme.heading(),
        ))))
        .title_bottom(crate::ui::panel_title(
            Line::from(Span::styled(
                "arrows, pgup/pgdn, home/end scroll | esc close",
                theme.internal(),
            ))
            .right_aligned(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // Always long enough to scroll: the notices alone run to thousands of
    // lines.
    let width = usize::from(inner.width.saturating_sub(2)).max(1);
    let height = usize::from(inner.height);
    panel.page_size = inner.height;
    let requested = panel.scroll;
    let lines = panel.lines(width, theme);
    let content_length = lines.len();
    let max_scroll = u16::try_from(content_length.saturating_sub(height)).unwrap_or(u16::MAX);
    let scroll = requested.min(max_scroll);
    // Only the rows on screen are handed to the paragraph.
    let start = usize::from(scroll);
    let visible = lines[start..(start + height).min(content_length)].to_vec();
    panel.max_scroll = max_scroll;
    panel.scroll = scroll;
    frame.render_widget(
        Paragraph::new(visible).style(theme.body()),
        Rect {
            width: inner.width.saturating_sub(2),
            ..inner
        },
    );
    let mut state = ScrollbarState::new(content_length)
        .position(start)
        .viewport_content_length(height);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .track_style(theme.panel_border())
            .thumb_symbol("█")
            .thumb_style(theme.scrollbar_thumb()),
        inner,
        &mut state,
    );
}

pub(super) fn render_mcp(frame: &mut Frame, area: Rect, panel: &mut McpPanel, theme: &Theme) {
    paint_panel(frame, area, theme);
    if let Some(form) = panel.form.as_ref() {
        render_mcp_form(frame, area, form, theme);
        return;
    }
    if let Some(selected) = panel.tools {
        render_mcp_tools(frame, area, panel, selected, theme);
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);
    let rows = panel
        .servers
        .iter()
        .map(|server| {
            let state = mcp_state_label(server.state);
            let filtered = server.filtered_tools.filter(|filtered| *filtered > 0);
            let tools = (server.tool_count > 0 || filtered.is_some()).then(|| {
                let filtered = filtered
                    .map(|filtered| format!(", {filtered} filtered"))
                    .unwrap_or_default();
                format!(" ({}{filtered})", server.tool_count)
            });
            ListItem::new(format!(
                "{}  {}{}  [{} · {}]",
                server.name,
                state,
                tools.unwrap_or_default(),
                runtime_label(server),
                source_label(server.source)
            ))
        })
        .collect::<Vec<_>>();
    frame.render_stateful_widget(
        List::new(rows)
            .highlight_symbol("> ")
            .highlight_style(theme.selected())
            .block(
                crate::ui::panel_block()
                    .border_style(theme.panel_border())
                    .title(crate::ui::panel_title(match &panel.runtime {
                        Some(runtime) => format!("MCP servers on {runtime}"),
                        None => "MCP servers".to_owned(),
                    }))
                    .title_bottom(crate::ui::panel_title(
                        Line::from(Span::styled(
                            "n add | e edit | d remove | space toggle | t tools | r reconnect | esc close",
                            theme.internal(),
                        ))
                        .right_aligned(),
                    )),
            ),
        chunks[0],
        &mut panel.selection,
    );
    let detail = panel.selected().map_or_else(
        || "No MCP servers configured.".to_owned(),
        |server| {
            let connection = server_definition_display(server);
            let mut text = format!(
                "{} (runtime {})\n{}",
                server.name,
                runtime_label(server),
                connection
            );
            if let Some(message) = &server.message {
                text.push_str("\n\n");
                text.push_str(message);
            }
            if let Some(auth) = panel
                .auth
                .as_ref()
                .filter(|auth| auth.server == server.name)
            {
                text.push_str("\n\nAuthorization URL:\n");
                text.push_str(&auth.authorization_url);
                text.push_str(
                    "\n\nWaiting for the browser to return to this machine. If it runs on \
                     another machine, paste the URL it was redirected to.",
                );
            }
            text
        },
    );
    let hint = panel.selected().and_then(|server| {
        if panel
            .auth
            .as_ref()
            .is_some_and(|auth| auth.server == server.name)
        {
            Some("c copy URL | paste redirect | esc cancel")
        } else if server.state == McpServerState::NeedsAuth {
            Some("a authenticate")
        } else {
            None
        }
    });
    let mut block = crate::ui::panel_block()
        .border_style(theme.panel_border())
        .title(crate::ui::panel_title("Connection details"));
    if let Some(hint) = hint {
        block = block.title_bottom(crate::ui::panel_title(
            Line::from(Span::styled(hint, theme.internal())).right_aligned(),
        ));
    }
    frame.render_widget(
        Paragraph::new(detail)
            .wrap(Wrap { trim: false })
            .block(block),
        chunks[1],
    );
}

/// The selected server's tools by its own names: space leaves one out or
/// takes it back.
fn render_mcp_tools(
    frame: &mut Frame,
    area: Rect,
    panel: &McpPanel,
    selected: usize,
    theme: &Theme,
) {
    let tools = panel.selected_tools();
    let name = panel
        .selected()
        .map_or_else(String::new, |server| server.name.clone());
    let rows = if tools.is_empty() {
        vec![ListItem::new(Line::styled(
            "The server has listed no tools.",
            theme.muted(),
        ))]
    } else {
        tools
            .iter()
            .map(|(tool, filtered)| {
                if *filtered {
                    ListItem::new(Line::styled(format!("[ ] {tool}  left out"), theme.muted()))
                } else {
                    ListItem::new(Line::styled(format!("[x] {tool}"), theme.body()))
                }
            })
            .collect()
    };
    let mut state = ListState::default();
    state.select((!tools.is_empty()).then(|| selected.min(tools.len() - 1)));
    frame.render_stateful_widget(
        List::new(rows)
            .highlight_symbol("> ")
            .highlight_style(theme.selected())
            .block(
                crate::ui::panel_block()
                    .border_style(theme.panel_border())
                    .title(crate::ui::panel_title(format!("Tools of {name}")))
                    .title_bottom(crate::ui::panel_title(
                        Line::from(Span::styled(
                            "space leave out / take back | esc servers",
                            theme.internal(),
                        ))
                        .right_aligned(),
                    )),
            ),
        area,
        &mut state,
    );
}

fn render_mcp_form(frame: &mut Frame, area: Rect, form: &McpForm, theme: &Theme) {
    let transport = match form.transport {
        McpTransport::Stdio => "stdio",
        McpTransport::Http => "http",
    };
    let extras_label = match form.transport {
        McpTransport::Stdio => "Args JSON array",
        McpTransport::Http => "Headers JSON object",
    };
    let mut rows = vec![
        (McpFormFocus::Name, "Name", form.name.as_str().to_owned()),
        (McpFormFocus::Transport, "Transport", transport.into()),
        (
            McpFormFocus::Endpoint,
            "Command / URL",
            form.endpoint.as_str().to_owned(),
        ),
        (
            McpFormFocus::Extras,
            extras_label,
            form.extras.as_str().to_owned(),
        ),
    ];
    if form.transport == McpTransport::Stdio {
        rows.extend([
            (
                McpFormFocus::Environment,
                "Env JSON object",
                form.environment.as_str().to_owned(),
            ),
            (
                McpFormFocus::Cwd,
                "Working directory",
                form.cwd.as_str().to_owned(),
            ),
        ]);
    }
    rows.extend([
        (
            McpFormFocus::IncludeTools,
            "Include tools (patterns, comma-separated; empty: all)",
            form.include_tools.as_str().to_owned(),
        ),
        (
            McpFormFocus::ExcludeTools,
            "Exclude tools (patterns, comma-separated)",
            form.exclude_tools.as_str().to_owned(),
        ),
        (
            McpFormFocus::AlwaysLoadTools,
            "Always load tools (patterns sent up front rather than deferred)",
            form.always_load_tools.as_str().to_owned(),
        ),
        (
            McpFormFocus::AlwaysLoad,
            "Always load every tool",
            form.always_load.to_string(),
        ),
        (
            McpFormFocus::Instructions,
            "Show the server's instructions with its tools",
            form.instructions.to_string(),
        ),
        (McpFormFocus::Enabled, "Enabled", form.enabled.to_string()),
        if form.runtime.is_some() {
            (
                McpFormFocus::Persist,
                "Copies",
                if form.shared {
                    "one for the runtime, shared by its workspaces".into()
                } else {
                    "one per workspace".into()
                },
            )
        } else {
            (McpFormFocus::Persist, "Save", form.persist.label().into())
        },
        (McpFormFocus::Submit, "Submit", "press enter".into()),
    ]);
    let lines = rows
        .into_iter()
        .map(|(focus, label, value)| {
            let marker = if form.focus == focus { ">" } else { " " };
            Line::from(vec![
                Span::styled(format!("{marker} {label}: "), theme.muted()),
                Span::styled(
                    value,
                    if form.focus == focus {
                        theme.selected()
                    } else {
                        theme.body()
                    },
                ),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            crate::ui::panel_block()
                .border_style(theme.panel_border())
                .title(crate::ui::panel_title(if form.editing {
                    "Edit MCP server"
                } else {
                    "Add MCP server"
                }))
                .title_bottom(crate::ui::panel_title(
                    Line::from(Span::styled(
                        "tab fields | arrows choices | enter save | esc cancel",
                        theme.internal(),
                    ))
                    .right_aligned(),
                )),
        ),
        area,
    );
}

pub(super) fn render_usage(frame: &mut Frame, area: Rect, panel: &mut UsagePanel, theme: &Theme) {
    paint_panel(frame, area, theme);
    let base_block = crate::ui::panel_block()
        .border_style(theme.panel_border())
        .title(crate::ui::panel_title(Line::from(Span::styled(
            "Usage",
            theme.heading(),
        ))));
    let inner = base_block.inner(area);
    let mut content_width = usize::from(inner.width);
    let mut lines = usage_panel_lines(panel, content_width, theme);
    let mut scrollable = lines.len() > usize::from(inner.height);
    if scrollable {
        content_width = content_width.saturating_sub(2);
        lines = usage_panel_lines(panel, content_width, theme);
        scrollable = lines.len() > usize::from(inner.height);
    }
    let content_length = lines.len();
    panel.page_size = inner.height;
    panel.max_scroll =
        u16::try_from(content_length.saturating_sub(usize::from(inner.height))).unwrap_or(u16::MAX);
    panel.scroll = panel.scroll.min(panel.max_scroll);

    let hint = if scrollable {
        "arrows scroll | esc close"
    } else {
        "esc close"
    };
    let block = base_block.title_bottom(crate::ui::panel_title(
        Line::from(Span::styled(hint, theme.internal())).right_aligned(),
    ));
    frame.render_widget(block, area);

    let paragraph_area = Rect {
        width: inner.width.saturating_sub(if scrollable { 2 } else { 0 }),
        ..inner
    };
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.body())
            .scroll((panel.scroll, 0)),
        paragraph_area,
    );
    if scrollable {
        let mut state = ScrollbarState::new(content_length)
            .position(usize::from(panel.scroll))
            .viewport_content_length(usize::from(inner.height));
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(theme.panel_border())
                .thumb_symbol("█")
                .thumb_style(theme.scrollbar_thumb()),
            inner,
            &mut state,
        );
    }
}

fn usage_panel_lines(panel: &UsagePanel, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    if panel.loading {
        return vec![Line::from(Span::styled("Loading usage...", theme.body()))];
    }

    let usages = [
        panel.session.as_ref().map(|result| &result.usage),
        panel.tree.as_ref().map(|result| &result.usage),
    ];
    let stats = StatsWidths::from_usages(usages);
    let table = TableWidths::from_usages(usages);
    let mut lines = Vec::new();
    if !panel.ids.is_empty() {
        lines.extend(
            panel
                .ids
                .iter()
                .map(|line| Line::from(Span::styled(line.clone(), theme.body()))),
        );
        lines.push(Line::default());
    }
    if !panel.cache.is_empty() {
        lines.push(Line::from(Span::styled("Prompt cache", theme.heading())));
        lines.extend(
            panel
                .cache
                .iter()
                .map(|line| Line::from(Span::styled(line.clone(), theme.body()))),
        );
        lines.push(Line::default());
    }
    lines.extend(usage_section_lines(
        "This session",
        None,
        false,
        None,
        usages[0],
        width,
        &stats,
        &table,
        theme,
    ));
    lines.push(Line::default());
    let tree_session_count = panel.tree.as_ref().and_then(|result| result.session_count);
    // What the tree's files take on disk follows its count of sessions.
    let storage = panel
        .tree
        .as_ref()
        .and_then(|result| result.storage_bytes)
        .map(|bytes| format!("{} on disk", cookie_agent_protocol::human_bytes(bytes)));
    let qualifier = [
        tree_session_count.map(|count| format!("{} sessions", format_count(count))),
        storage,
    ]
    .into_iter()
    .flatten()
    .map(|part| format!("· {part}"))
    .reduce(|left, right| format!("{left} {right}"));
    lines.extend(usage_section_lines(
        "Session tree",
        qualifier.as_deref(),
        tree_session_count == Some(1),
        panel
            .tree_corrupt
            .then_some("Tree usage unavailable: corrupted delegation record"),
        usages[1],
        width,
        &stats,
        &table,
        theme,
    ));
    lines
}

#[allow(clippy::too_many_arguments)]
fn usage_section_lines(
    title: &str,
    qualifier: Option<&str>,
    degenerate_tree: bool,
    unavailable_message: Option<&'static str>,
    usage: Option<&UsageRollup>,
    width: usize,
    stats: &StatsWidths,
    table: &TableWidths,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![section_header(title, qualifier, width, theme)];
    if let Some(message) = unavailable_message {
        lines.push(Line::from(Span::styled(message, theme.muted())));
        return lines;
    }
    let Some(usage) = usage else {
        lines.push(Line::from(Span::styled(
            "No usage available.",
            theme.muted(),
        )));
        return lines;
    };
    if degenerate_tree {
        lines.push(Line::from(Span::styled(
            "No delegated sessions — totals match this session.",
            theme.muted(),
        )));
        return lines;
    }
    if usage.request_count == 0 {
        lines.push(Line::from(Span::styled(
            "No usage recorded yet.",
            theme.muted(),
        )));
        return lines;
    }
    lines.extend(stats.lines(usage, width, theme));
    if !usage.by_model.is_empty() {
        lines.push(Line::default());
        lines.extend(table.lines(usage, width, theme));
    }
    lines
}

fn section_header(
    title: &str,
    qualifier: Option<&str>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = vec![Span::styled(title.to_owned(), theme.heading())];
    let mut used = title.len();
    if let Some(qualifier) = qualifier {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(qualifier.to_owned(), theme.muted()));
        used += qualifier.len() + 1;
    }
    let dashes = width.saturating_sub(used + 1);
    if dashes >= 4 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled("─".repeat(dashes), theme.panel_border()));
    }
    Line::from(spans)
}

#[derive(Default)]
struct StatsWidths {
    values: [usize; 3],
    stacked_value: usize,
}

impl StatsWidths {
    fn from_usages(usages: [Option<&UsageRollup>; 2]) -> Self {
        let mut widths = Self::default();
        for usage in usages.into_iter().flatten() {
            let values = stats_values(usage);
            for (index, value) in values.iter().enumerate() {
                let column = match index {
                    2 | 5 => 1,
                    3 | 6 => 2,
                    _ => 0,
                };
                widths.values[column] = widths.values[column].max(value.len());
                widths.stacked_value = widths.stacked_value.max(value.len());
            }
        }
        widths
    }

    fn lines(&self, usage: &UsageRollup, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let values = stats_values(usage);
        let grid_width =
            (10 + 1 + self.values[0]) + 3 + (6 + 1 + self.values[1]) + 3 + (9 + 1 + self.values[2]);
        if grid_width > width {
            return [
                "Requests",
                "Input",
                "Output",
                "Reasoning",
                "Cache read",
                "Cache write",
                "Cache hit",
                "Cost",
            ]
            .into_iter()
            .zip(values)
            .map(|(label, value)| stat_line(&[(label, 11, value, self.stacked_value)], theme))
            .collect();
        }
        vec![
            stat_line(
                &[("Requests", 10, values[0].clone(), self.values[0])],
                theme,
            ),
            stat_line(
                &[
                    ("Input", 10, values[1].clone(), self.values[0]),
                    ("Output", 6, values[2].clone(), self.values[1]),
                    ("Reasoning", 9, values[3].clone(), self.values[2]),
                ],
                theme,
            ),
            stat_line(
                &[
                    ("Cache read", 10, values[4].clone(), self.values[0]),
                    ("Write", 6, values[5].clone(), self.values[1]),
                    ("Hit", 9, values[6].clone(), self.values[2]),
                ],
                theme,
            ),
            stat_line(&[("Cost", 10, values[7].clone(), self.values[0])], theme),
        ]
    }
}

fn stats_values(usage: &UsageRollup) -> [String; 8] {
    [
        format_count(usage.request_count),
        format_count(usage.input_tokens),
        format_count(usage.output_tokens),
        format_count(usage.reasoning_tokens),
        format_count(usage.cache_read_tokens),
        format_count(usage.cache_write_tokens),
        CacheHit::of(usage).label_or(HIT_RATE_NA),
        format_cost(usage.estimated_cost_usd),
    ]
}

fn stat_line(cells: &[(&str, usize, String, usize)], theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, (label, label_width, value, value_width)) in cells.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("   "));
        }
        spans.push(Span::styled(
            format!("{label:<label_width$} "),
            theme.muted(),
        ));
        let style = if value == "unpriced" || value == "n/a" {
            theme.muted()
        } else {
            theme.body()
        };
        spans.push(Span::styled(format!("{value:>value_width$}"), style));
    }
    Line::from(spans)
}

#[derive(Default)]
struct TableWidths {
    req: usize,
    input: usize,
    output: usize,
    reasoning: usize,
    hit: usize,
    cost: usize,
}

impl TableWidths {
    fn from_usages(usages: [Option<&UsageRollup>; 2]) -> Self {
        let mut widths = Self {
            req: 3,
            input: 5,
            output: 6,
            reasoning: 9,
            hit: 3,
            cost: 4,
        };
        for usage in usages.into_iter().flatten() {
            for model in usage.by_model.values() {
                widths.req = widths.req.max(format_count(model.request_count).len());
                widths.input = widths.input.max(format_count(model.input_tokens).len());
                widths.output = widths.output.max(format_count(model.output_tokens).len());
                widths.reasoning = widths
                    .reasoning
                    .max(format_count(model.reasoning_tokens).len());
                widths.hit = widths
                    .hit
                    .max(CacheHit::of_model(model).label_or(HIT_RATE_NA).len());
                widths.cost = widths.cost.max(format_cost(model.estimated_cost_usd).len());
            }
        }
        widths
    }

    fn lines(&self, usage: &UsageRollup, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let columns = self.columns(width);
        let mut lines = vec![self.header_line(&columns, theme)];
        lines.extend(
            models_by_cost(usage)
                .into_iter()
                .map(|(name, model)| self.model_line(name.to_string(), model, &columns, theme)),
        );
        lines
    }

    fn columns(&self, width: usize) -> TableColumns {
        let mut visible = [true; 5];
        let column_widths = [self.req, self.input, self.output, self.reasoning, self.hit];
        let model_width = |visible: &[bool; 5]| {
            let fixed = 2
                + 2
                + self.cost
                + visible
                    .iter()
                    .zip(column_widths)
                    .filter_map(|(visible, width)| visible.then_some(2 + width))
                    .sum::<usize>();
            width.saturating_sub(fixed)
        };
        for drop in [3, 4, 2, 0, 1] {
            if model_width(&visible) >= 16 {
                break;
            }
            visible[drop] = false;
        }
        TableColumns {
            visible,
            model: model_width(&visible).max(8),
        }
    }

    fn header_line(&self, columns: &TableColumns, theme: &Theme) -> Line<'static> {
        let mut text = format!("  {:<width$}", "MODEL", width = columns.model);
        self.push_columns(
            &mut text,
            columns,
            ["REQ", "INPUT", "OUTPUT", "REASONING", "HIT"],
            "COST",
        );
        Line::from(Span::styled(text, theme.muted()))
    }

    fn model_line(
        &self,
        name: String,
        model: &ModelUsageRollup,
        columns: &TableColumns,
        theme: &Theme,
    ) -> Line<'static> {
        let name = truncate_with_ellipsis(&name, columns.model);
        let values = [
            format_count(model.request_count),
            format_count(model.input_tokens),
            format_count(model.output_tokens),
            format_count(model.reasoning_tokens),
            CacheHit::of_model(model).label_or(HIT_RATE_NA),
        ];
        let mut spans = vec![
            Span::raw("  "),
            Span::styled(
                format!("{name:<width$}", width = columns.model),
                theme.body(),
            ),
        ];
        let widths = [self.req, self.input, self.output, self.reasoning, self.hit];
        for (index, value) in values.into_iter().enumerate() {
            if columns.visible[index] {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    format!("{value:>width$}", width = widths[index]),
                    if value == "n/a" {
                        theme.muted()
                    } else {
                        theme.body()
                    },
                ));
            }
        }
        let cost = format_cost(model.estimated_cost_usd);
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            format!("{cost:>width$}", width = self.cost),
            if cost == "unpriced" {
                theme.muted()
            } else {
                theme.body()
            },
        ));
        Line::from(spans)
    }

    fn push_columns(
        &self,
        text: &mut String,
        columns: &TableColumns,
        values: [&str; 5],
        cost: &str,
    ) {
        let widths = [self.req, self.input, self.output, self.reasoning, self.hit];
        for (index, value) in values.into_iter().enumerate() {
            if columns.visible[index] {
                text.push_str(&format!("  {value:>width$}", width = widths[index]));
            }
        }
        text.push_str(&format!("  {cost:>width$}", width = self.cost));
    }
}

/// What the table's hit-rate column shows where it has no room to
/// explain why there is no rate.
const HIT_RATE_NA: &str = "n/a";

struct TableColumns {
    visible: [bool; 5],
    model: usize,
}

pub(super) fn action_label(action: &PermissionAction) -> &str {
    action.as_str()
}

mod runtimes;
pub(super) use runtimes::{
    AttachStep, DraftRuntime, MachineAction, MachineRequest, RuntimeHits, RuntimePanel, RuntimeRow,
    RuntimeView, draft_runtime_rows, render_runtimes, row_groups, runtime_rows,
};

mod runtime_agents;
pub(super) use runtime_agents::{AcpAgentForm, AcpFormFocus, AgentsView};

mod permissions;
pub(super) use permissions::{
    PermissionForm, PermissionFormFocus, PermissionHits, PermissionPanel, PermissionRow,
    permission_actions, render_permissions, step_effect,
};
#[cfg(test)]
pub(super) use permissions::{permission_rows, sample_permissions};
#[cfg(test)]
pub(super) use runtimes::{MachineEntry, sample_machines};

#[cfg(test)]
mod tests;
