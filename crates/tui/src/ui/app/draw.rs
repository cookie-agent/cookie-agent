//! Frame composition and panel rendering for [`App`].

use cookie_agent_client_state::activity::{
    session_has_live_work, session_waits_on_background_work,
};

use super::*;

/// What the bar says while the run waits for the user's approval.
const WAITING_FOR_USER: &str = "✋ waiting for your approval";
/// The bar while a message is on its way, and once the daemon is slow to
/// take it.
const SENDING: &str = "⇡ sending";
const DAEMON_SLOW: &str = "daemon slow";

/// What the bar's context part ends in once the context is past the window.
const OVER_WINDOW: &str = "over window";

impl App {
    /// The viewed session's prompt cache badge, when it has a clock.
    pub(in crate::ui) fn cache_badge(
        &self,
    ) -> Option<cookie_agent_client_state::cache::CacheBadge> {
        let state = self
            .viewed_session()
            .and_then(|session_id| self.store.sessions.get(&session_id))?;
        let clock = state.cache_clock?;
        let plan = self
            .selected_session_meta()
            .and_then(|meta| meta.cache_compaction.clone());
        Some(clock.badge(
            jiff::Timestamp::now(),
            state.active_run.is_some(),
            plan.as_ref(),
        ))
    }

    /// What the usage panel says of the viewed session's prompt cache.
    pub(in crate::ui) fn cache_detail_lines(&self) -> Vec<String> {
        let Some(state) = self
            .viewed_session()
            .and_then(|session_id| self.store.sessions.get(&session_id))
        else {
            return Vec::new();
        };
        let (Some(clock), Some(badge)) = (state.cache_clock, self.cache_badge()) else {
            return Vec::new();
        };
        let plan = self
            .selected_session_meta()
            .and_then(|meta| meta.cache_compaction.clone());
        cookie_agent_client_state::cache::detail_lines(
            &clock,
            &badge,
            plan.as_ref(),
            jiff::Timestamp::now(),
            &jiff::tz::TimeZone::system(),
        )
    }

    /// The text of the status line's cache part, for the idle redraw check.
    pub(in crate::ui) fn cache_status_text(&self) -> Option<String> {
        self.cache_badge()
            .map(|badge| cookie_agent_client_state::cache::badge_text(&badge))
    }

    /// The status line's cache part for `badge`, and its style.
    fn cache_part(
        &self,
        badge: &cookie_agent_client_state::cache::CacheBadge,
    ) -> (String, ratatui::style::Style) {
        use cookie_agent_client_state::cache::{CacheBadge, CacheHeat, badge_text};
        let mut text = badge_text(badge);
        // A compaction before expiry is planned.
        if matches!(badge, CacheBadge::Counting { planned: true, .. }) {
            text.push('•');
        }
        match badge {
            CacheBadge::Compacting => {
                let glyph = ['◐', '◓', '◑', '◒'][usize::from(self.clock_bucket())];
                (format!("{glyph} {text}"), self.theme.accent())
            }
            CacheBadge::Counting {
                heat: CacheHeat::Expired,
                ..
            } => (format!("❄ {text}"), self.theme.faint()),
            CacheBadge::Counting {
                heat: CacheHeat::Cooling,
                ..
            } => (format!("🔥 {text}"), self.theme.warning()),
            CacheBadge::Counting {
                heat: CacheHeat::Warm,
                ..
            } => (format!("🔥 {text}"), self.theme.muted()),
            // Hot with no time to show yet: the cache's lifetime is not
            // known until the turn's usage arrives.
            _ if text.is_empty() => ("🔥 …".to_owned(), self.theme.hot()),
            _ => (format!("🔥 {text}"), self.theme.hot()),
        }
    }

    /// The exact Message panel title `Agent • Model[Variant]` with separate
    /// structured agent, model, and bracketed variant hit regions. The model
    /// reads by its display name, falling back to its `provider/model-id`
    /// when the runtime snapshot knows no distinct name. Only the
    /// agent name is bold — typographic emphasis, never a color marker. The
    /// separator, model, and variant subtract the bold the focused border
    /// would otherwise lend them, so they stay regular.
    pub(super) fn message_title_spans(&self) -> Vec<Span<'static>> {
        let mut spans = self.selection_title_spans();
        // A new session's draft says so: the first message creates it.
        if self.new_session_draft.is_some() {
            spans.push(Span::styled(
                " · new session",
                Style::default().remove_modifier(Modifier::BOLD),
            ));
        }
        spans
    }

    fn selection_title_spans(&self) -> Vec<Span<'static>> {
        let regular = Style::default().remove_modifier(Modifier::BOLD);
        match self.new_session_draft.as_ref().or(self.draft.as_ref()) {
            // An ACP agent's model and effort options read as the model and
            // variant.
            Some(draft) if self.draft_is_acp() => {
                let (model, effort) = self
                    .acp_model_and_effort()
                    .unwrap_or_else(|| ("agent's model".to_owned(), None));
                // Where it runs: `claude · on local`, one segment with the
                // agent, whose picker chooses both.
                let agent = match self.runs_on_label() {
                    Some(runtime) => format!("{} · on {runtime}", draft.agent),
                    None => draft.agent.to_string(),
                };
                let mut spans = vec![Span::styled(
                    agent,
                    Style::default().add_modifier(Modifier::BOLD),
                )];
                spans.push(Span::styled(" • ", regular));
                spans.push(Span::styled(model, regular));
                if let Some(effort) = effort {
                    spans.push(Span::styled(format!("[{effort}]"), regular));
                }
                spans
            }
            Some(draft) => vec![
                Span::styled(
                    draft.agent.to_string(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(" • ", regular),
                Span::styled(
                    self.runtime.model_names().short_label(&draft.model.model),
                    regular,
                ),
                Span::styled(
                    format!("[{}]", crate::state::variant_label(&draft.model)),
                    regular,
                ),
            ],
            None => {
                let text = match self.runtime.phase() {
                    RuntimePhase::Loading => "loading runtime snapshot",
                    RuntimePhase::Empty => EMPTY_RUNTIME_GUIDANCE,
                    RuntimePhase::ErrorRetry => "runtime error — retry",
                    RuntimePhase::Ready | RuntimePhase::Stale | RuntimePhase::Bootstrap => {
                        "select an agent and model"
                    }
                };
                // Raw text keeps the border accent inheritance, exactly as
                // the styled composition does for its regular segments.
                vec![Span::raw(text.to_owned())]
            }
        }
    }

    pub(in crate::ui) fn draw(&mut self, frame: &mut ratatui::Frame) {
        // The warm cream surface is painted beneath everything first so
        // unstyled cells still land on the light theme; overlays then paint
        // their own panels over it instead of clearing to the terminal.
        frame.render_widget(Block::default().style(self.theme.surface()), frame.area());
        self.hit_map.clear();
        self.ux.compact = crate::ui::compact(frame.area());
        // A wide screen keeps the session sidebar at its left; the rest
        // lays out beside it, and the bar spans both.
        let screen = frame.area();
        let sidebar = self.sidebar_area(screen);
        let main = sidebar.map_or(screen, |sidebar| {
            Rect::new(
                screen.x + sidebar.width,
                screen.y,
                screen.width - sidebar.width,
                screen.height,
            )
        });
        // The draft chips say what the next message gives its model.
        self.follow_deliveries();
        // The composer takes one text row by default and grows with its
        // soft-wrapped content up to the ceiling; the layout reclaims those
        // rows from the conversation pane. The row count comes from the same
        // scrollbar-aware wrap width the renderer uses, so the box never
        // changes height (or re-wraps) because the track appeared.
        let input_text_rows = u16::try_from(self.input.composer_rows(main.width.saturating_sub(2)))
            .unwrap_or(u16::MAX)
            .clamp(1, crate::ui::input::MAX_TEXT_ROWS);
        let tree_entries = self.tree_entries();
        let tree_rows = if self.agent_panel_visible() {
            tree_entries.len().max(2)
        } else {
            0
        };
        let mut layout = crate::ui::terminal_layout_with_tree_rows(
            main,
            tree_rows,
            self.queue_strip_height(),
            self.goal_bar_visible(),
            self.background_bar_visible() || self.onboarding_notice_visible(),
            input_text_rows,
        );
        if sidebar.is_some() {
            layout.bar = Rect::new(screen.x, layout.bar.y, screen.width, layout.bar.height);
        }
        self.render_sidebar(frame, sidebar);
        self.render_tree(frame, layout.agent, &tree_entries);
        // The restart banner, or while the connection is down the
        // disconnect banner, takes the conversation's top row while there
        // is room for both.
        let (banner, conversation) = if (self.reconnecting || self.restart_banner_text().is_some())
            && layout.conversation.height > 3
        {
            let banner = Rect::new(
                layout.conversation.x,
                layout.conversation.y,
                layout.conversation.width,
                1,
            );
            let conversation = Rect::new(
                layout.conversation.x,
                layout.conversation.y + 1,
                layout.conversation.width,
                layout.conversation.height - 1,
            );
            (banner, conversation)
        } else {
            (Rect::default(), layout.conversation)
        };
        if self.reconnecting {
            self.render_restart_banner(frame, Rect::default());
            self.render_reconnect_banner(frame, banner);
        } else {
            self.hit_map.ux.reconnect_retry = None;
            self.render_restart_banner(frame, banner);
        }
        // The held banner takes the conversation's last row, above the
        // composer, while there is room.
        let (held, conversation) = if self.held_banner_text().is_some() && conversation.height > 3 {
            (
                Rect::new(
                    conversation.x,
                    conversation.y + conversation.height - 1,
                    conversation.width,
                    1,
                ),
                Rect::new(
                    conversation.x,
                    conversation.y,
                    conversation.width,
                    conversation.height - 1,
                ),
            )
        } else {
            (Rect::default(), conversation)
        };
        // An archived session shows its Archived page in place of the
        // conversation and everything down to the composer.
        if self.archived_page().is_some() {
            self.render_held_banner(frame, Rect::default());
            let page = Rect::new(
                conversation.x,
                conversation.y,
                conversation.width,
                layout.input.bottom().saturating_sub(conversation.y),
            );
            self.render_archived_page(frame, page);
            self.dim_while_disconnected(frame, page);
        } else {
            self.render_session_view(frame, &layout, conversation, held);
        }
        let bottom_bar = self.bottom_bar_line(layout.bar.width);
        let span_rect = |target_span| {
            let mut column = layout.bar.x;
            for (index, span) in bottom_bar.line.spans.iter().enumerate() {
                let width =
                    UnicodeWidthStr::width(span.content.as_ref()).min(usize::from(u16::MAX)) as u16;
                if index == target_span {
                    let visible = layout
                        .bar
                        .x
                        .saturating_add(layout.bar.width)
                        .saturating_sub(column)
                        .min(width);
                    return (visible > 0).then(|| Rect::new(column, layout.bar.y, visible, 1));
                }
                column = column.saturating_add(width);
            }
            None
        };
        self.hit_map.permission_mode = bottom_bar.mode_span.and_then(span_rect);
        self.hit_map.session_cost = bottom_bar.cost_span.and_then(span_rect);
        self.hit_map.session_cache = bottom_bar.cache_span.and_then(span_rect);
        self.hit_map.project_label = bottom_bar.project_span.and_then(span_rect);
        self.hit_map.goal_shortcut = bottom_bar.goal_span.and_then(span_rect);
        self.hit_map.ux.waiting_badge = bottom_bar.badge_span.and_then(span_rect);
        frame.render_widget(
            Paragraph::new(bottom_bar.line).style(self.theme.panel()),
            layout.bar,
        );
        if let Some(approval) = self.current_approval().cloned() {
            self.hit_map.approval_actions =
                self.render_approval(frame, &approval, main, layout.input.bottom());
        } else if let Some(question) = self.current_question().cloned() {
            self.render_question(frame, &question, main, layout.input.bottom());
        }
        // A modal or the command palette floats over the screen, which
        // steps back behind it.
        if self.modal != Modal::None || self.command_palette_visible() {
            let buffer = frame.buffer_mut();
            let area = buffer.area;
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    let cell = &mut buffer[(x, y)];
                    let style = self.theme.dimmed(cell.style());
                    cell.set_style(style);
                }
            }
        }
        match self.modal {
            Modal::GoalDetail => self.render_goal_detail(frame),
            Modal::Background => self.render_background_panel(frame),
            Modal::Queue => self.render_queue_panel(frame),
            Modal::Plugins => self.render_plugin_panel(frame),
            Modal::AgentDocuments => self.render_agent_documents_panel(frame),
            Modal::Config => self.render_config_panel(frame),
            Modal::Onboarding => self.render_onboarding_panel(frame),
            Modal::Memory => self.render_memory_panel(frame),
            Modal::Cron => self.render_cron_panel(frame),
            Modal::Webhooks => self.render_webhook_panel(frame),
            Modal::Forwards => self.render_forward_panel(frame),
            Modal::Files => self.render_files_panel(frame),
            Modal::Projects => self.render_project_picker(frame),
            Modal::Sessions => {
                // The compact profile gives the picker every row between
                // the pane's header and the bar.
                let screen = frame.area();
                let area = if self.ux.compact && screen.height > 4 {
                    Rect::new(screen.x, screen.y + 1, screen.width, screen.height - 2)
                } else {
                    centered(screen, 72, 60)
                };
                self.render_session_search(frame, area);
                self.render_session_rename(frame, area);
            }
            Modal::Agents => {
                // Normal delegated-session selection is pinned to its frozen
                // child agent. `/new` always owns an independent root draft.
                if self.new_session_draft.is_none()
                    && let Some(pin) = self.delegated_pin_reason()
                {
                    let agent = self
                        .selected_session_meta()
                        .map(|meta| meta.creation_selection.agent.to_string())
                        .unwrap_or_default();
                    let description = self
                        .agents
                        .iter()
                        .find(|candidate| {
                            candidate.id.as_str() == agent
                                && candidate.preset
                                    == self
                                        .selected_session_meta()
                                        .and_then(|meta| meta.creation_selection.preset.clone())
                        })
                        .map(|candidate| candidate.description.clone())
                        .unwrap_or_else(|| "frozen child agent".into());
                    self.render_picker(
                        frame,
                        "Agent — fixed (delegated session)",
                        vec![format!("{agent} — {description}"), pin],
                        None,
                        centered(frame.area(), 56, 44),
                        Some("esc: close"),
                    );
                } else {
                    self.render_agent_picker(frame, centered(frame.area(), 56, 44));
                }
            }
            Modal::AgentOptions => {
                let area = centered(frame.area(), 56, 44);
                self.clamp_picker_selection();
                let width = usize::from(inner_rect(area).width.saturating_sub(2));
                let (title, entries) = self.agent_option_rows(width);
                self.render_picker_lines(
                    frame,
                    &title,
                    entries,
                    Some("The agent offers no options."),
                    area,
                    Some("↑↓ move · enter: select · esc: close"),
                );
            }
            Modal::Presets => {
                let mut entries =
                    vec![format!("{} (shared agents)", super::agents::DEFAULT_PRESET)];
                entries.extend(self.preset_names());
                self.render_picker(
                    frame,
                    "Agent preset — next root run and future new sessions",
                    entries,
                    None,
                    centered(frame.area(), 48, 40),
                    Some("↑↓ move · enter: select · esc: close"),
                );
            }
            Modal::Models => {
                self.render_model_picker(frame, centered(frame.area(), 56, 44));
            }
            Modal::Variants => {
                let title = self.variant_step_model.as_ref().map_or_else(
                    || "Variant".to_owned(),
                    |model| format!("Variant — {model}"),
                );
                let area = centered(frame.area(), 48, 40);
                self.clamp_picker_selection();
                let width = usize::from(inner_rect(area).width.saturating_sub(2));
                let entries = self.variant_step_rows(width);
                self.render_picker_lines(
                    frame,
                    &title,
                    entries,
                    None,
                    area,
                    Some("↑↓ move · enter: select · esc: back"),
                );
            }
            Modal::ConnectProviders => {
                let match_count = self.filtered_providers().len();
                let provider_count = self.providers.len();
                let title =
                    format!("Connect provider ({match_count}/{provider_count}) · Enter: details");
                let area = centered(frame.area(), 78, 64);
                paint_panel(frame, area, &self.theme);
                let input_height = 3.min(area.height);
                let input_area = Rect::new(area.x, area.y, area.width, input_height);
                let catalog_refresh = self.catalog_refresh_available();
                let rendered_input = crate::ui::pickers::render_search_input(
                    frame,
                    input_area,
                    &mut self.provider_search,
                    &self.theme,
                    catalog_refresh,
                );
                self.hit_map.picker_input = Some(InputHit {
                    rect: input_area,
                    text_rect: rendered_input.text_rect,
                    // Single-row search inputs never reach the composer
                    // ceiling, so they never carry a scrollbar.
                    scrollbar: None,
                });
                let remaining = Rect::new(
                    area.x,
                    area.y.saturating_add(input_height),
                    area.width,
                    area.height.saturating_sub(input_height),
                );
                // The catalog line leads so a long refresh error is never
                // clipped behind the fixed store copy.
                let mut copy_lines = Vec::new();
                if let Some(snapshot) = self.runtime.snapshot() {
                    let style = if crate::ui::provider::catalog_needs_attention(snapshot) {
                        self.theme.warning()
                    } else {
                        self.theme.internal()
                    };
                    copy_lines.push(Line::from(Span::styled(
                        crate::ui::provider::catalog_status_line(snapshot),
                        style,
                    )));
                }
                copy_lines.push(Line::from(DURABLE_PROVIDER_COPY));
                let copy_width = usize::from(remaining.width.saturating_sub(2)).max(1);
                let copy_rows = copy_lines
                    .iter()
                    .map(|line| line.width().div_ceil(copy_width).max(1))
                    .sum::<usize>();
                let copy_height = u16::try_from(copy_rows)
                    .unwrap_or(u16::MAX)
                    .saturating_add(2)
                    .min(remaining.height);
                let copy = Rect::new(remaining.x, remaining.y, remaining.width, copy_height);
                frame.render_widget(
                    Paragraph::new(copy_lines).wrap(Wrap { trim: false }).block(
                        crate::ui::panel_block()
                            .border_style(self.theme.panel_border())
                            .title(crate::ui::panel_title("Global provider store")),
                    ),
                    copy,
                );
                let picker = Rect::new(
                    remaining.x,
                    remaining.y.saturating_add(copy_height),
                    remaining.width,
                    remaining.height.saturating_sub(copy_height),
                );
                self.render_picker(
                    frame,
                    &title,
                    self.filtered_providers()
                        .iter()
                        .map(|provider| {
                            row_label(
                                provider,
                                &self.models,
                                self.provider_operations.get(&provider.id),
                            )
                        })
                        .collect(),
                    if self.providers.is_empty() {
                        Some("No providers are available in the runtime snapshot.")
                    } else if match_count == 0 {
                        Some("No providers match the filter.")
                    } else {
                        None
                    },
                    picker,
                    Some("↑↓ move · enter: details · esc: close"),
                );
            }
            Modal::ConnectDetails => {
                // Listed models need the extra height.
                let height = if self.connect_provider.as_ref().is_some_and(|provider| {
                    !provider.unavailable_models.is_empty()
                        || self
                            .models
                            .iter()
                            .any(|model| model.key.provider_id() == provider.id)
                }) {
                    84
                } else {
                    62
                };
                self.render_connect_details(frame, centered(frame.area(), 80, height));
            }
            Modal::ConnectSetup => {
                self.render_connect_setup(frame, centered(frame.area(), 86, 86));
            }
            Modal::ConnectError => {
                self.render_connect_error(frame, centered(frame.area(), 86, 80));
            }
            Modal::DisconnectConfirm => {
                self.render_disconnect_confirm(frame, centered(frame.area(), 72, 42));
            }
            Modal::UserMessage => {
                self.render_user_menu(frame, centered(frame.area(), 52, 26));
            }
            Modal::RevertConfirm | Modal::ForkConfirm => {
                self.render_revert_confirm(frame, frame.area());
            }
            Modal::RestartConfirm => {
                self.render_restart_confirm(frame, frame.area());
            }
            Modal::AttachConfirm => {
                self.render_attach_offer(frame, frame.area());
            }
            Modal::Mcp => {
                crate::ui::management::render_mcp(
                    frame,
                    centered(frame.area(), 88, 82),
                    &mut self.mcp_panel,
                    &self.theme,
                );
            }
            Modal::Runtimes => {
                let rows = self.runtime_rows();
                self.hit_map.runtimes = crate::ui::management::render_runtimes(
                    frame,
                    centered(frame.area(), 88, 70),
                    &mut self.runtime_panel,
                    &rows,
                    self.session_tools
                        .as_ref()
                        .filter(|_| self.new_session_draft.is_none()),
                    &self.theme,
                );
            }
            Modal::Permissions => {
                let mode = (self.new_session_draft.is_some() || self.selected.is_some())
                    .then(|| self.displayed_permission_mode());
                self.hit_map.permissions = crate::ui::management::render_permissions(
                    frame,
                    frame.area(),
                    &mut self.permission_panel,
                    mode,
                    &self.theme,
                );
            }
            Modal::Usage => {
                crate::ui::management::render_usage(
                    frame,
                    centered(frame.area(), 86, 78),
                    &mut self.usage_panel,
                    &self.theme,
                );
            }
            Modal::About => {
                crate::ui::management::render_about(
                    frame,
                    centered(frame.area(), 86, 78),
                    &mut self.about_panel,
                    &self.theme,
                );
            }
            Modal::Keys => self.render_keys_panel(frame),
            Modal::PermissionModes => self.render_mode_picker(frame),
            Modal::None => {}
        }
        if self.command_palette_visible() {
            self.render_command_palette(frame, centered(frame.area(), 68, 60));
        }
        // The hotkey grace runs only while the approval is what the user
        // actually sees on top.
        let approval_on_top = (self.modal == Modal::None && self.palette.is_none())
            .then(|| self.current_approval())
            .flatten()
            .map(|approval| (approval.approval_id, approval.request_revision));
        self.note_approval_on_top(approval_on_top, Instant::now());
        // Selection sits beneath hover: both are pure cell-style patches,
        // and the hover affordance always wins where they overlap.
        self.apply_selection(frame);
        // Hover is the very last pass: a pure cell-style patch over whatever
        // was rendered, so it can never change layout or hit geometry.
        self.refresh_hover();
        self.apply_hover(frame);
        emoji_backend::bind_emoji_shadows(frame.buffer_mut());
        fence_emoji_spill(frame.buffer_mut());
    }

    pub(super) fn bottom_bar_line(&self, width: u16) -> BottomBarRender {
        let width = usize::from(width);
        if width == 0 {
            return BottomBarRender {
                line: Line::default(),
                mode_span: None,
                cost_span: None,
                cache_span: None,
                project_span: None,
                goal_span: None,
                badge_span: None,
            };
        }

        let cwd = self.runtime_label();
        let working = self.working_state();
        // Waiting on the user is the one state that asks for them, in the
        // warning colour.
        let waits_for_user = matches!(working, Some(WorkingState::WaitingForUser));
        let cwd = working.map_or(cwd, |working| {
            let glyph = ['◐', '◓', '◑', '◒'][usize::from(self.clock_bucket())];
            let label = match working {
                WorkingState::Compacting => "compacting".to_owned(),
                WorkingState::Working => "working".to_owned(),
                WorkingState::WaitingForUser => return WAITING_FOR_USER.to_owned(),
                WorkingState::Reviewing { calls, since } => {
                    let calls = if calls == 1 {
                        "1 call".to_owned()
                    } else {
                        format!("{calls} calls")
                    };
                    match since {
                        Some(since) => format!(
                            "reviewing {calls}… {}",
                            crate::ui::transcript::waited_for(since, jiff::Timestamp::now())
                        ),
                        None => format!("reviewing {calls}…"),
                    }
                }
                WorkingState::Queued(count) => format!("{count} queued"),
            };
            format!("{glyph} {label}")
        });
        // A message on its way says so, and a slow daemon in the warning
        // colour (docs/site/specs/send-feedback.md).
        let outbox_bar = self.outbox_bar();
        let cwd = match outbox_bar {
            Some(super::OutboxBar::Slow) => DAEMON_SLOW.to_owned(),
            Some(super::OutboxBar::Sending) => SENDING.to_owned(),
            None => cwd,
        };
        // While the connection is down, that is what the bar says.
        let disconnected = self.reconnecting;
        let cwd = if disconnected {
            super::disconnect::DISCONNECTED.to_owned()
        } else {
            cwd
        };
        // Where the daemon runs leads: its address, or `standalone`; the
        // compact profile leaves the address out.
        let cwd = match &self.connection_label {
            Some(connection) if !self.ux.compact => format!("{connection} · {cwd}"),
            _ => cwd,
        };

        let state = self
            .viewed_session()
            .and_then(|session_id| self.store.sessions.get(&session_id));
        let context_tokens = state.and_then(|state| state.context_tokens);
        // No token data → no context segment at all; a bare dash would be
        // noise. The percentage degrades away before the count does.
        let context = context_tokens.map(|tokens| format!("ctx {}", format_token_count(tokens)));
        // An ACP agent reports its own window; a model's comes from the
        // catalog.
        let context_limit = state
            .and_then(|state| state.context_window)
            .or_else(|| {
                self.draft
                    .as_ref()
                    .and_then(|draft| self.model_descriptor(&draft.model.model))
                    .or_else(|| {
                        state
                            .and_then(latest_resolved_model_key)
                            .and_then(|key| self.model_descriptor(key))
                    })
                    .map(|descriptor| descriptor.capabilities.context_tokens)
            })
            .filter(|limit| *limit > 0);
        let context_with_percentage = match (context_tokens, context_limit) {
            // Past the window (a switch to a smaller model) the percentage
            // would read 1703%: say so instead, in the warning colour.
            (Some(tokens), Some(limit)) if tokens > limit => context
                .as_ref()
                .map(|context| format!("{context} {OVER_WINDOW}")),
            (Some(tokens), Some(limit)) => {
                let percentage = tokens.saturating_mul(100).saturating_add(limit / 2) / limit;
                context
                    .as_ref()
                    .map(|context| format!("{context} ({percentage}%)"))
            }
            _ => context.clone(),
        };
        let cost = state
            .and_then(|state| state.estimated_cost_usd)
            .map(format_cost_usd);
        // The prompt cache's heat: `🔥 41m`, `❄ cache expired`, or
        // `◐ compacting`, after the cost and before the context.
        let cache = self.cache_badge().map(|badge| self.cache_part(&badge));
        let cache_text = cache.as_ref().map(|(text, _)| text.as_str());
        // An ACP agent's own mode is the session's permission mode.
        // Yolo approves every ask: it says so, in the warning colour.
        let yolo = self.agent_mode().is_none()
            && self.displayed_permission_mode() == cookie_agent_protocol::PermissionMode::Yolo;
        let mode_label = self.agent_mode().map_or_else(
            || {
                let name = cookie_agent_client_state::permission_modes::mode_name(
                    self.displayed_permission_mode(),
                );
                if yolo {
                    format!("⚠ {name}")
                } else {
                    name.to_owned()
                }
            },
            |option| cookie_agent_client_state::acp::current_name(&option),
        );
        let mode = mode_label.as_str();
        // While something runs, the bar says how to stop it.
        let hint = if self.run_stoppable() {
            "esc esc to stop"
        } else if self.ux.compact {
            "^P commands"
        } else {
            "ctrl+p commands"
        };
        let goal_hint =
            if self.projected_goal().is_some() && width >= UnicodeWidthStr::width(mode) + 15 {
                "    F6 goal"
            } else {
                ""
            };
        // The next fire of a cron job into the session on screen, or one
        // waiting there (docs/site/specs/session-schedules.md, D4).
        let fire = self.viewed_session().and_then(|session| {
            cookie_agent_client_state::session_schedules::next_fire(session, self.cron_panel.jobs())
                .map(|next| {
                    format!(
                        "◷ {}",
                        cookie_agent_client_state::session_schedules::next_fire_text(
                            &next,
                            jiff::Timestamp::now()
                        )
                    )
                })
        });
        // The active forwards, beside the next fire
        // (docs/site/specs/forwards.md section 8.2).
        let fire = match (fire, self.active_forwards()) {
            (fire, 0) => fire,
            (None, count) => Some(format!("⇄ {count}")),
            (Some(fire), count) => Some(format!("{fire}  ⇄ {count}")),
        };
        #[derive(Clone, Copy)]
        struct Candidate<'a> {
            fire: Option<&'a str>,
            cost: Option<&'a str>,
            cache: Option<&'a str>,
            context: Option<&'a str>,
            hint: bool,
        }
        let render_candidate = |candidate: Candidate<'_>| {
            let mut rendered = mode.to_owned();
            if let Some(fire) = candidate.fire {
                rendered.push_str("    ");
                rendered.push_str(fire);
            }
            if let Some(cost) = candidate.cost {
                rendered.push_str("    ");
                rendered.push_str(cost);
            }
            if let Some(cache) = candidate.cache {
                rendered.push_str("    ");
                rendered.push_str(cache);
            }
            if let Some(context) = candidate.context {
                rendered.push_str("    ");
                rendered.push_str(context);
            }
            rendered.push_str(goal_hint);
            if candidate.hint {
                rendered.push_str("    ");
                rendered.push_str(hint);
            }
            rendered
        };
        // What gives way first: the hint, the next fire, the cost, the
        // cache, the context's percentage, then the context.
        let mut candidates = Vec::with_capacity(7);
        candidates.push(Candidate {
            fire: fire.as_deref(),
            cost: cost.as_deref(),
            cache: cache_text,
            context: context_with_percentage.as_deref(),
            hint: true,
        });
        candidates.push(Candidate {
            fire: fire.as_deref(),
            cost: cost.as_deref(),
            cache: cache_text,
            context: context_with_percentage.as_deref(),
            hint: false,
        });
        candidates.push(Candidate {
            fire: None,
            cost: cost.as_deref(),
            cache: cache_text,
            context: context_with_percentage.as_deref(),
            hint: false,
        });
        if cost.is_some() {
            candidates.push(Candidate {
                fire: None,
                cost: None,
                cache: cache_text,
                context: context_with_percentage.as_deref(),
                hint: false,
            });
        }
        if cache_text.is_some() && context_with_percentage.is_some() {
            candidates.push(Candidate {
                fire: None,
                cost: None,
                cache: None,
                context: context_with_percentage.as_deref(),
                hint: false,
            });
        }
        if context_with_percentage != context {
            candidates.push(Candidate {
                fire: None,
                cost: None,
                cache: None,
                context: context.as_deref(),
                hint: false,
            });
        }
        candidates.push(Candidate {
            fire: None,
            cost: None,
            cache: None,
            context: None,
            hint: false,
        });
        let selected = candidates.into_iter().find(|candidate| {
            UnicodeWidthStr::width(render_candidate(*candidate).as_str()) <= width
        });
        let right = selected.map_or_else(|| truncate_with_ellipsis(mode, width), render_candidate);
        let right_width = UnicodeWidthStr::width(right.as_str()).min(width);
        let right_start = width.saturating_sub(right_width);
        // Other sessions waiting for the user: a badge before the mode,
        // while the left keeps room of its own.
        let badge = self
            .waiting_badge()
            .filter(|badge| right_start >= UnicodeWidthStr::width(badge.as_str()) + 3 + 12);
        let badge_width = badge
            .as_ref()
            .map_or(0, |badge| UnicodeWidthStr::width(badge.as_str()) + 3);
        let left_width = right_start.saturating_sub(4 + badge_width);
        // While no run is active the project leads, a link to its picker;
        // where the session works follows, giving way first.
        let mut spans = Vec::new();
        let mut project_span = None;
        let mut used = 0;
        if let Some(project) = self.bar_project_label().filter(|_| left_width > 0) {
            let project = truncate_with_ellipsis(&project, left_width);
            used = UnicodeWidthStr::width(project.as_str());
            project_span = Some(spans.len());
            spans.push(Span::styled(project, self.theme.assistant()));
        }
        let rest_width = if project_span.is_some() {
            left_width.saturating_sub(used + 3)
        } else {
            left_width
        };
        let left = if rest_width == 0 {
            String::new()
        } else if project_span.is_some() {
            format!(" · {}", truncate_with_ellipsis(&cwd, rest_width))
        } else {
            truncate_with_ellipsis(&cwd, rest_width)
        };
        used += UnicodeWidthStr::width(left.as_str());
        let padding = right_start.saturating_sub(used + badge_width);
        let padding = " ".repeat(padding);
        let warned = if disconnected {
            Some(super::disconnect::DISCONNECTED)
        } else if outbox_bar == Some(super::OutboxBar::Slow) {
            Some(DAEMON_SLOW)
        } else {
            waits_for_user.then_some(WAITING_FOR_USER)
        };
        match warned
            .and_then(|label| left.rfind(label))
            .map(|at| left.split_at(at))
        {
            Some((before, label)) => {
                spans.push(Span::styled(before.to_owned(), self.theme.muted()));
                spans.push(Span::styled(
                    label.to_owned(),
                    self.theme.warning().add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(padding, self.theme.muted()));
            }
            None => spans.push(Span::styled(format!("{left}{padding}"), self.theme.muted())),
        }
        let badge_span = badge.map(|badge| {
            spans.push(Span::styled(
                badge,
                self.theme.warning().add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("   "));
            spans.len() - 2
        });
        let mode_text = selected.map_or(right.as_str(), |_| mode);
        let mode_span = (!mode_text.is_empty()).then_some(spans.len());
        spans.push(Span::styled(
            mode_text.to_owned(),
            if yolo {
                self.theme.warning()
            } else {
                self.theme.accent()
            },
        ));
        let mut cost_span = None;
        let mut cache_span = None;
        let mut goal_span = None;
        if let Some(candidate) = selected {
            if let Some(fire) = candidate.fire {
                spans.push(Span::styled("    ", self.theme.muted()));
                spans.push(Span::styled(fire.to_owned(), self.theme.muted()));
            }
            if let Some(cost) = candidate.cost {
                spans.push(Span::styled("    ", self.theme.muted()));
                cost_span = Some(spans.len());
                spans.push(Span::styled(cost.to_owned(), self.theme.muted()));
            }
            if let Some(text) = candidate.cache
                && let Some((_, style)) = &cache
            {
                spans.push(Span::styled("    ", self.theme.muted()));
                cache_span = Some(spans.len());
                spans.push(Span::styled(text.to_owned(), *style));
            }
            if let Some(context) = candidate.context {
                spans.push(Span::styled("    ", self.theme.muted()));
                match context.strip_suffix(OVER_WINDOW) {
                    Some(context) => {
                        spans.push(Span::styled(context.to_owned(), self.theme.muted()));
                        spans.push(Span::styled(OVER_WINDOW, self.theme.warning()));
                    }
                    None => spans.push(Span::styled(context.to_owned(), self.theme.muted())),
                }
            }
            if !goal_hint.is_empty() {
                spans.push(Span::raw("    "));
                goal_span = Some(spans.len());
                spans.push(Span::styled(goal_hint.trim_start(), self.theme.link()));
            }
            if candidate.hint {
                spans.push(Span::styled("    ", self.theme.muted()));
                let (key, label) = hint.split_once(' ').unwrap_or((hint, ""));
                spans.push(Span::styled(key, self.theme.body()));
                spans.push(Span::styled(format!(" {label}"), self.theme.muted()));
            }
        }
        BottomBarRender {
            line: Line::from(spans),
            mode_span,
            cost_span,
            cache_span,
            project_span,
            goal_span,
            badge_span,
        }
    }

    /// The session's own view below the banners: its conversation, the
    /// strips and bars above the composer, and the composer.
    fn render_session_view(
        &mut self,
        frame: &mut ratatui::Frame,
        layout: &crate::ui::UiLayout,
        conversation: Rect,
        held: Rect,
    ) {
        self.render_held_banner(frame, held);
        self.render_conversation(frame, conversation);
        self.render_start_screen(frame);
        self.dim_while_disconnected(frame, conversation);
        self.tint_find_hits(frame);
        self.render_queue_strip(frame, layout.queue);
        if self.background_bar_visible() {
            self.render_background_bar(frame, layout.background);
        } else {
            self.hit_map.background_bar = None;
            // The notice takes the background bar's row while no call runs
            // in the background.
            if self.onboarding_notice_visible() {
                self.render_onboarding_notice(frame, layout.background);
            }
        }
        self.render_goal_bar(frame, layout.goal);
        let title_spans = self.message_title_spans();
        let composer_focused = self.composer_focused();
        let read_only = self
            .selected
            .filter(|_| self.new_session_draft.is_none())
            .and_then(|session| self.read_only_sessions.get(&session));
        let placeholder = match read_only {
            Some(ReadOnly::Foreign) => {
                "Read-only snapshot: another cookie process owns this session".to_owned()
            }
            Some(ReadOnly::Failed(error)) => format!("Couldn't resume this session: {error}"),
            None if self.newline_hint => {
                "Type a message · / for commands · ctrl+j newline".to_owned()
            }
            None => "Type a message · / for commands".to_owned(),
        };
        let rendered_input = crate::ui::input::render(
            frame,
            layout.input,
            &mut self.input,
            composer_focused,
            Line::from(title_spans.clone()),
            Some(placeholder.as_str()),
            &self.theme,
        );
        self.render_resume_retry(frame, rendered_input.text_rect);
        // Agent, Model, and the complete bracketed Variant suffix are separate
        // clickable regions inside the canonical title. The bullet is decoration.
        self.hit_map.title_segments = if self.new_session_draft.is_none() && self.draft.is_none() {
            Vec::new()
        } else {
            let segments = [
                Some(TitleSegment::Agent),
                None,
                Some(TitleSegment::Model),
                Some(TitleSegment::Variant),
            ];
            rendered_input
                .title_rect
                .map_or_else(Vec::new, |title_rect| {
                    let mut hits = Vec::new();
                    let mut column = title_rect.x;
                    let visible_end = title_rect.x.saturating_add(title_rect.width);
                    for (span, segment) in title_spans.iter().zip(segments) {
                        let width = UnicodeWidthStr::width(span.content.as_ref())
                            .min(usize::from(u16::MAX)) as u16;
                        let visible_width = visible_end.saturating_sub(column).min(width);
                        if let Some(segment) = segment
                            && visible_width > 0
                        {
                            hits.push(TitleSegmentHit {
                                rect: Rect::new(column, title_rect.y, visible_width, 1),
                                segment,
                            });
                        }
                        column = column.saturating_add(width);
                    }
                    hits
                })
        };
        let chips = self.render_attachment_chips(frame, layout.input);
        self.render_status(frame, layout.input, chips);
        self.hit_map.input = Some(InputHit {
            rect: layout.input,
            text_rect: rendered_input.text_rect,
            scrollbar: rendered_input.scrollbar,
        });
        // The find bar takes the composer's place while it is open.
        if self.ux.find.is_some() {
            self.render_find_bar(frame, layout.input);
            self.hit_map.input = None;
            self.hit_map.title_segments.clear();
        }
    }

    #[cfg(test)]
    pub(crate) fn draw_for_test(&mut self, frame: &mut ratatui::Frame) {
        self.draw(frame);
    }

    pub(in crate::ui) fn render_tree(
        &mut self,
        frame: &mut ratatui::Frame,
        area: Rect,
        entries: &[TreeEntry],
    ) {
        if area.height == 0 {
            self.tree_viewport_height = 0;
            self.hit_map.tree = None;
            self.hit_map.tree_rows.clear();
            return;
        }
        // The Agents panel has exactly clamp(visible row count, 1,
        // MAX_AGENT_PANEL_ROWS) text rows, with its borders outside that
        // count; a longer tree scrolls within those rows.
        let text_rows = entries.len().clamp(1, crate::ui::MAX_AGENT_PANEL_ROWS) as u16;
        let panel_height = text_rows.saturating_add(2).min(area.height);
        let panel = Rect::new(area.x, area.y, area.width, panel_height);
        let inner = inner_rect(panel);
        self.tree_viewport_height = usize::from(inner.height);
        if self.tree_cursor.is_none() {
            self.tree_cursor = self
                .selected
                .filter(|selected| entries.iter().any(|entry| entry.session_id == *selected))
                .or_else(|| entries.first().map(|entry| entry.session_id));
        }
        self.clamp_tree_view_with(entries);
        let cursor_index = self.tree_cursor_index(entries);
        self.hit_map.tree = Some(inner);
        self.hit_map.tree_rows = entries
            .iter()
            .enumerate()
            .skip(self.tree_offset)
            .take(usize::from(inner.height))
            .enumerate()
            .map(|(row, (_, entry))| {
                let depth = &entry.depth;
                // Expand geometry is projected from immutable hierarchy data,
                // never from cursor/watch prefixes that change with focus.
                let expand_rect = (*depth > 0 && entry.has_children).then(|| {
                    let indent_column = 2usize.saturating_mul(depth.saturating_sub(1));
                    Rect::new(
                        inner
                            .x
                            .saturating_add(u16::try_from(indent_column).unwrap_or(u16::MAX)),
                        inner.y + u16::try_from(row).unwrap_or(u16::MAX),
                        1,
                        1,
                    )
                });
                TreeRowHit {
                    rect: Rect::new(
                        inner.x,
                        inner.y + u16::try_from(row).unwrap_or(u16::MAX),
                        inner.width,
                        1,
                    ),
                    session_id: entry.session_id,
                    expand_rect,
                    fold: entry.fold.is_some(),
                }
            })
            .collect();
        let rows = entries
            .iter()
            .enumerate()
            .skip(self.tree_offset)
            .take(usize::from(inner.height))
            .map(|(index, entry)| {
                if let Some(fold) = entry.fold {
                    return Line::styled(tree_fold_text(entry.depth, fold), self.theme.muted());
                }
                let Some(session) = self
                    .tree
                    .as_ref()
                    .and_then(|tree| find_node(tree, entry.session_id))
                    .map(|node| &node.session)
                else {
                    return Line::default();
                };
                let label = self.tree_row_text(entry, session);
                // No marker glyphs: the watched session is bold and the
                // keyboard cursor takes its own accent (one row can be both).
                // Click-action hover keeps the glaze patch.
                // An archived subagent reads apart from the idle ones
                // listed with it.
                let mut style = if session.archived_at.is_some() {
                    self.theme.muted()
                } else {
                    self.theme.body()
                };
                if self.selected == Some(entry.session_id) {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if cursor_index == Some(index) {
                    style = style.patch(self.theme.tree_cursor());
                }
                // A restart's mark, the status cell's, draws in its own
                // colour.
                match label.find(INTERRUPTED_MARK).filter(|_| {
                    cookie_agent_client_state::queue_box::interrupted_by_restart(session)
                }) {
                    Some(at) => {
                        let end = at + INTERRUPTED_MARK.len();
                        Line::from(vec![
                            Span::styled(label[..at].to_owned(), style),
                            Span::styled(
                                label[at..end].to_owned(),
                                style.patch(self.theme.warning()),
                            ),
                            Span::styled(label[end..].to_owned(), style),
                        ])
                    }
                    None => Line::from(Span::styled(label, style)),
                }
            })
            .collect::<Vec<_>>();
        if entries.is_empty() {
            frame.render_widget(
                List::new(vec!["No sessions yet · /new starts one"])
                    .style(self.theme.muted())
                    .block(
                        crate::ui::panel_block()
                            .border_style(self.theme.panel_border())
                            .title(crate::ui::panel_title("Agents")),
                    ),
                panel,
            );
            return;
        }
        frame.render_widget(
            List::new(rows).block(
                crate::ui::panel_block()
                    .border_style(self.theme.panel_border())
                    .title(crate::ui::panel_title("Agents")),
            ),
            panel,
        );
    }

    /// The tree's metadata of `session_id`.
    #[cfg(test)]
    pub(in crate::ui) fn tree_meta(&self, session_id: SessionId) -> Option<&SessionMeta> {
        find_node(self.tree.as_ref()?, session_id).map(|node| &node.session)
    }

    /// [`Self::tree_row_text`] of `entry`, with its metadata from the tree.
    #[cfg(test)]
    pub(in crate::ui) fn tree_row_label(&self, entry: &TreeEntry) -> String {
        self.tree
            .as_ref()
            .and_then(|tree| find_node(tree, entry.session_id))
            .map(|node| self.tree_row_text(entry, &node.session))
            .unwrap_or_default()
    }

    /// One tree row, for `entry` whose metadata is `session`: exactly
    /// `agent-id:session-title` after its indent and status cells. The
    /// watched session and the cursor are marked by row style alone (see
    /// [`Self::render_tree`]); the expand marker sits at the row's indent
    /// depth so its hit region is stable.
    pub(in crate::ui) fn tree_row_text(&self, entry: &TreeEntry, session: &SessionMeta) -> String {
        let TreeEntry {
            session_id,
            depth,
            has_children,
            ..
        } = entry;
        let marker = if !has_children {
            " "
        } else if self.collapsed_sessions.contains(session_id) {
            "+"
        } else {
            "-"
        };
        let indent = if *depth == 0 {
            String::new()
        } else {
            format!("{}{} ", "  ".repeat(depth - 1), marker)
        };
        let mark = match session.status {
            // A daemon restart interrupted it: held, or listed so before
            // this daemon adopted it.
            _ if cookie_agent_client_state::queue_box::interrupted_by_restart(session) => {
                INTERRUPTED_MARK
            }
            SessionStatus::Running => "⏳",
            _ if session_waits_on_background_work(session) => "⏰",
            SessionStatus::Idle
            | SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Interrupted
            | SessionStatus::Unknown => "",
        };
        // Marks differ in width (`↻` takes one column, `⏳` two), so the
        // cell pads each to the same width and every title lines up.
        const TREE_STATUS_COLUMNS: usize = 3;
        let status = format!(
            "{mark}{}",
            " ".repeat(TREE_STATUS_COLUMNS.saturating_sub(UnicodeWidthStr::width(mark)))
        );
        let title = session
            .title
            .as_ref()
            .map(SessionTitle::to_string)
            .unwrap_or_else(|| "untitled".to_owned());
        let degraded = if session.skipped_events.is_empty() {
            ""
        } else {
            " !"
        };
        // Primary text is exactly `agent-id:session-title`; hierarchy and
        // status live in prefix cells only, and the row shows no session ID.
        let agent = if *depth == 0 && self.selected == Some(*session_id) {
            self.draft
                .as_ref()
                .map(|draft| draft.agent.clone())
                .unwrap_or_else(|| session.creation_selection.agent.clone())
        } else {
            session.creation_selection.agent.clone()
        };
        format!("{indent}{status}{agent}:{title}{degraded}")
    }

    pub(in crate::ui) fn tree_entries(&self) -> Vec<TreeEntry> {
        let mut entries = Vec::new();
        if let Some(tree) = &self.tree {
            // A session whose event log still holds only `SessionCreated`
            // (`last_event_seq == 1`, so no `UserInputSubmitted` yet) is an
            // empty, memory-only ghost on the engine side: it never renders
            // as a panel row. The watched session stays fully usable while
            // hidden and its row appears normally once its first message
            // lands. A rename bumps the sequence via `SessionTitleCommitted`,
            // so a named empty session stays visible — an explicit user act,
            // not a ghost.
            flatten_tree(
                tree,
                0,
                &self.collapsed_sessions,
                &crate::ui::pickers::TreeFolds {
                    open: &self.archive.open_groups,
                    reveal: self.selected,
                },
                &|meta| meta.last_event_seq > 1,
                &mut entries,
            );
        }
        entries
    }

    pub(super) fn tree_has_live_delegated_agents(&self) -> bool {
        fn has_live_descendant(tree: &SessionTree) -> bool {
            tree.children.iter().any(|child| {
                child.session.status == SessionStatus::Idle
                    || session_has_live_work(&child.session)
                    || has_live_descendant(child)
            })
        }

        self.tree.as_ref().is_some_and(has_live_descendant)
    }

    pub(super) fn agent_panel_visible(&self) -> bool {
        match self.agent_panel_mode {
            AgentPanelMode::Auto => {
                self.tree_has_live_delegated_agents() || !self.watching_root_session()
            }
            AgentPanelMode::Shown => true,
            AgentPanelMode::Hidden => false,
        }
    }

    pub(in crate::ui) fn command_is_available(&self, spec: &CommandSpec) -> bool {
        if spec.writes_session && !self.session_writable() {
            return false;
        }
        match spec.action {
            PaletteAction::Run(SlashCommand::ShowAgentPanel) => {
                self.agent_panel_mode != AgentPanelMode::Shown
            }
            PaletteAction::Run(SlashCommand::HideAgentPanel) => {
                self.agent_panel_mode != AgentPanelMode::Hidden
            }
            PaletteAction::Run(SlashCommand::AutoAgentPanel) => {
                self.agent_panel_mode != AgentPanelMode::Auto
            }
            PaletteAction::Run(SlashCommand::TranscriptReduced) => {
                self.tui_config.transcript
                    != cookie_agent_client_state::transcript_mode::TranscriptMode::Reduced
            }
            PaletteAction::Run(SlashCommand::TranscriptFull) => {
                self.tui_config.transcript
                    != cookie_agent_client_state::transcript_mode::TranscriptMode::Full
            }
            // The agent's own command stands in for these when it offers
            // it.
            PaletteAction::Compact => !self.agent_replaces("compact"),
            PaletteAction::Goal => !self.agent_replaces("goal"),
            // Attaching is offered only when the model takes some file.
            PaletteAction::Attach => self.attachments_offered(),
            // The session's agent options need an ACP agent that offers
            // some.
            PaletteAction::Run(SlashCommand::Options) => {
                self.viewed_acp().is_some_and(|acp| !acp.options.is_empty())
            }
            // A job or a webhook for this session needs one on screen.
            PaletteAction::Run(SlashCommand::CronNew | SlashCommand::WebhooksNew) => {
                self.viewed_session().is_some()
            }
            _ => true,
        }
    }

    pub(in crate::ui) fn render_picker(
        &mut self,
        frame: &mut ratatui::Frame,
        title: &str,
        entries: Vec<String>,
        empty_message: Option<&str>,
        area: Rect,
        hint: Option<&str>,
    ) {
        self.clamp_picker_selection();
        self.hit_map.picker = Some(area);
        self.hit_map.picker_rows = crate::ui::pickers::render(
            frame,
            crate::ui::pickers::PickerChrome {
                title,
                empty_message,
                hint,
            },
            entries,
            area,
            &mut self.picker_state,
            &self.theme,
        )
        .into_iter()
        .map(|(rect, index)| PickerRowHit { rect, index })
        .collect();
    }

    /// A picker of styled rows, which style their own selection (as
    /// `pickers::document_id_row` does).
    pub(in crate::ui) fn render_picker_lines(
        &mut self,
        frame: &mut ratatui::Frame,
        title: &str,
        entries: Vec<Line<'static>>,
        empty_message: Option<&str>,
        area: Rect,
        hint: Option<&str>,
    ) {
        self.clamp_picker_selection();
        self.hit_map.picker = Some(area);
        self.hit_map.picker_rows = crate::ui::pickers::render_lines(
            frame,
            crate::ui::pickers::PickerChrome {
                title,
                empty_message,
                hint,
            },
            entries,
            area,
            &mut self.picker_state,
            &self.theme,
            self.theme.selected_overlay(),
        )
        .into_iter()
        .map(|(rect, index)| PickerRowHit { rect, index })
        .collect();
    }

    pub(super) fn render_agent_picker(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let input_height = 3.min(area.height);
        let input_area = Rect::new(area.x, area.y, area.width, input_height);
        let rendered_input = crate::ui::pickers::render_search_input(
            frame,
            input_area,
            &mut self.agent_search,
            &self.theme,
            false,
        );
        self.hit_map.picker_input = Some(InputHit {
            rect: input_area,
            text_rect: rendered_input.text_rect,
            scrollbar: None,
        });

        let picker = Rect::new(
            area.x,
            area.y.saturating_add(input_height),
            area.width,
            area.height.saturating_sub(input_height),
        );
        self.clamp_picker_selection();
        let selected = self.picker_state.selected();
        let total = self.agent_picker_candidates().len();
        let choices = self.filtered_agent_choices();
        let match_count = self.filtered_agent_picker_candidates().len();
        let row_width = usize::from(inner_rect(picker).width.saturating_sub(2));
        let attached = self.agent_runtimes();
        let prompt = self.agent_filter_is_a_prompt();
        let entries = if prompt {
            // The filter is the new session's first message: one Enter
            // starts the draft's agent with it.
            self.picker_state.select(Some(0));
            let agent = self
                .new_session_draft
                .as_ref()
                .map(|draft| draft.agent.to_string())
                .unwrap_or_default();
            vec![
                Line::from(vec![
                    Span::styled(
                        "Start with ",
                        self.theme.body().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(agent, self.theme.accent().add_modifier(Modifier::BOLD)),
                    Span::styled(
                        ", send this message",
                        self.theme.body().add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(Span::styled(
                    truncate_with_ellipsis(
                        &format!("No agent matches “{}”.", self.agent_search.query().trim()),
                        row_width,
                    ),
                    self.theme.muted(),
                )),
            ]
        } else {
            choices
                .iter()
                .enumerate()
                .map(|(index, choice)| {
                    agent_picker_row(
                        choice.agent,
                        &attached,
                        choice.runtime.as_ref(),
                        row_width,
                        selected == Some(index),
                        &self.theme,
                    )
                })
                .collect()
        };
        // The preset a new session takes; the catalog revision the
        // descriptors came from is the daemon's bookkeeping, not the user's.
        let title = if self.new_session_draft.is_some() {
            format!(
                "Agent ({match_count}/{total}) — preset: {}",
                self.selected_preset_label()
            )
        } else {
            format!("Agent ({match_count}/{total})")
        };
        let empty_message = if total == 0 {
            Some("No root-runnable agents are available.")
        } else if match_count == 0 && !prompt {
            Some("No agents match the filter.")
        } else {
            None
        };

        self.hit_map.picker = Some(picker);
        self.hit_map.picker_rows = crate::ui::pickers::render_lines(
            frame,
            crate::ui::pickers::PickerChrome {
                title: &title,
                empty_message,
                hint: Some(if prompt {
                    "enter: start · esc: search"
                } else {
                    "↑↓ move · enter: select · esc: search"
                }),
            },
            entries,
            picker,
            &mut self.picker_state,
            &self.theme,
            self.theme.selected_overlay(),
        )
        .into_iter()
        .map(|(rect, index)| PickerRowHit { rect, index })
        .collect();
    }

    pub(super) fn render_model_picker(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let input_height = 3.min(area.height);
        let input_area = Rect::new(area.x, area.y, area.width, input_height);
        let catalog_refresh = self.catalog_refresh_available();
        let rendered_input = crate::ui::pickers::render_search_input(
            frame,
            input_area,
            &mut self.model_search,
            &self.theme,
            catalog_refresh,
        );
        self.hit_map.picker_input = Some(InputHit {
            rect: input_area,
            text_rect: rendered_input.text_rect,
            scrollbar: None,
        });

        let picker = Rect::new(
            area.x,
            area.y.saturating_add(input_height),
            area.width,
            area.height.saturating_sub(input_height),
        );
        let models = self.filtered_draft_models();
        let total = self.draft_models().len();
        let title = format!("Model ({}/{total})", models.len());
        let row_width = usize::from(inner_rect(picker).width.saturating_sub(2));
        self.clamp_picker_selection();
        let selected = self.picker_state.selected();
        let mut entries = models
            .iter()
            .enumerate()
            .map(|(index, selection)| {
                model_picker_row(
                    selection,
                    self.model_descriptor(&selection.model)
                        .map(|descriptor| descriptor.display_name.as_str()),
                    row_width,
                    selected == Some(index),
                    &self.theme,
                )
            })
            .collect::<Vec<_>>();
        // Unavailable models trail the selectable rows as a dimmed group;
        // selection is clamped to the selectable rows above them.
        let unavailable = self.filtered_unavailable_models();
        if !unavailable.is_empty() {
            let header = if models.is_empty() {
                format!(
                    "No selectable models · unavailable ({}):",
                    unavailable.len()
                )
            } else {
                format!("Unavailable ({}) — not selectable", unavailable.len())
            };
            entries.push(Line::from(Span::styled(
                truncate_with_ellipsis(&header, row_width),
                self.theme.muted(),
            )));
            if models.is_empty()
                && let Some(snapshot) = self
                    .runtime
                    .snapshot()
                    .filter(|snapshot| crate::ui::provider::catalog_needs_attention(snapshot))
            {
                entries.push(Line::from(Span::styled(
                    truncate_with_ellipsis(
                        &format!("  {}", crate::ui::provider::catalog_status_line(snapshot)),
                        row_width,
                    ),
                    self.theme.warning(),
                )));
            }
            entries.extend(unavailable.iter().map(|(provider, model)| {
                let key = format!("{provider}/{}", model.id);
                let name = if model.display_name.as_str() == model.id.as_str() {
                    key
                } else {
                    format!("{} {key}", model.display_name)
                };
                Line::from(Span::styled(
                    truncate_with_ellipsis(
                        &format!(
                            "  {name} — {}",
                            crate::ui::provider::unavailable_model_reason(model)
                        ),
                        row_width,
                    ),
                    self.theme.muted(),
                ))
            }));
        }
        let empty_message = if total == 0 {
            Some("No models are available for this draft.")
        } else if models.is_empty() {
            Some("No models match the filter.")
        } else {
            None
        };

        self.hit_map.picker = Some(picker);
        self.hit_map.picker_rows = crate::ui::pickers::render_lines(
            frame,
            crate::ui::pickers::PickerChrome {
                title: &title,
                empty_message,
                hint: Some("↑↓ move · enter: select · esc: search"),
            },
            entries,
            picker,
            &mut self.picker_state,
            &self.theme,
            self.theme.selected_overlay(),
        )
        .into_iter()
        .filter(|(_, index)| *index < models.len())
        .map(|(rect, index)| PickerRowHit { rect, index })
        .collect();
    }

    pub(super) fn render_session_search(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let input_height = 3.min(area.height);
        let input_area = Rect::new(area.x, area.y, area.width, input_height);
        let rendered_input = crate::ui::pickers::render_search_input(
            frame,
            input_area,
            &mut self.session_search,
            &self.theme,
            false,
        );
        self.hit_map.picker_input = Some(InputHit {
            rect: input_area,
            text_rect: rendered_input.text_rect,
            // Single-row search inputs never reach the composer ceiling, so
            // they never carry a scrollbar.
            scrollbar: None,
        });

        let picker = Rect::new(
            area.x,
            area.y.saturating_add(input_height),
            area.width,
            area.height.saturating_sub(input_height),
        );
        self.hit_map.picker = Some(picker);
        self.clamp_picker_selection();
        // The last row, or two when the buttons need them, holds the
        // picker's actions; the sessions fill the rest.
        let action_rows = self.session_picker_action_rows(inner_rect(picker).width);
        self.refresh_session_search_rows_cache();
        let picker_total = self.picker_sessions().count();
        let rows = &self.session_search_rows_cache.rows;
        let session_count = rows.iter().filter(|row| row.session_id().is_some()).count();
        let title = format!(
            "{} ({session_count}/{picker_total})",
            self.session_scope_title()
        );
        frame.render_widget(
            crate::ui::panel_block()
                .border_style(self.theme.panel_border())
                .title(crate::ui::panel_title(title))
                .style(self.theme.panel()),
            picker,
        );
        let panel_inner = inner_rect(picker);
        let action_rows = action_rows.min(panel_inner.height.saturating_sub(1).max(1));
        let actions_row = Rect::new(
            panel_inner.x,
            panel_inner.bottom().saturating_sub(action_rows),
            panel_inner.width,
            panel_inner.height.min(action_rows),
        );
        let inner = Rect {
            height: panel_inner.height.saturating_sub(action_rows),
            ..panel_inner
        };
        self.hit_map.picker_rows.clear();
        if session_count == 0 {
            self.render_session_picker_empty(frame, inner);
            self.render_session_picker_actions(frame, actions_row, frame.area());
            return;
        }

        let selected = self
            .picker_state
            .selected()
            .unwrap_or(0)
            .min(session_count - 1);
        let selected_visual = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.session_id().is_some())
            .nth(selected)
            .map_or(0, |(index, _)| index);
        let viewport_height = usize::from(inner.height);
        let max_start = rows.len().saturating_sub(viewport_height);
        let start = selected_visual
            .saturating_add(1)
            .saturating_sub(viewport_height)
            .min(max_start);
        let mut selectable_index = rows[..start]
            .iter()
            .filter(|row| row.session_id().is_some())
            .count();
        for (line, row) in rows.iter().skip(start).take(viewport_height).enumerate() {
            let row_area = Rect::new(
                inner.x,
                inner
                    .y
                    .saturating_add(u16::try_from(line).unwrap_or(u16::MAX)),
                inner.width,
                1,
            );
            match row {
                SessionSearchRow::Header { group, day } => {
                    let heading = if self.ux.compact {
                        crate::ui::pickers::group_heading(*group).to_owned()
                    } else {
                        day.heading(*group)
                    };
                    frame.render_widget(
                        Paragraph::new(format!(
                            "  {}",
                            truncate_with_ellipsis(&heading, inner.width.saturating_sub(2).into(),)
                        ))
                        .style(self.theme.muted()),
                        row_area,
                    );
                }
                SessionSearchRow::Session {
                    label,
                    interrupted,
                    compact,
                    ..
                } if self.ux.compact => {
                    let is_selected = selectable_index == selected;
                    let line = self.compact_session_row(
                        label,
                        interrupted.clone(),
                        compact,
                        is_selected,
                        usize::from(inner.width),
                    );
                    let paragraph = Paragraph::new(line);
                    frame.render_widget(
                        if is_selected {
                            paragraph.style(self.theme.selected())
                        } else {
                            paragraph
                        },
                        row_area,
                    );
                    self.hit_map.picker_rows.push(PickerRowHit {
                        rect: row_area,
                        index: selectable_index,
                    });
                    selectable_index += 1;
                }
                SessionSearchRow::Session {
                    label, interrupted, ..
                } => {
                    let is_selected = selectable_index == selected;
                    let prefix = if is_selected { "> " } else { "  " };
                    // Long titles ellipsize instead of hard-clipping at the
                    // panel edge; the agent/id metadata yields first.
                    let label = truncate_with_ellipsis(label, inner.width.saturating_sub(2).into());
                    // A restart's mark draws in its own colour while the
                    // cut leaves it whole.
                    let line = match interrupted
                        .clone()
                        .filter(|mark| label.get(mark.clone()) == Some(INTERRUPTED_MARK))
                    {
                        Some(mark) => Line::from(vec![
                            Span::raw(format!("{prefix}{}", &label[..mark.start])),
                            Span::styled(label[mark.clone()].to_owned(), self.theme.warning()),
                            Span::raw(label[mark.end..].to_owned()),
                        ]),
                        None => Line::raw(format!("{prefix}{label}")),
                    };
                    let paragraph = Paragraph::new(line);
                    frame.render_widget(
                        if is_selected {
                            paragraph.style(self.theme.selected())
                        } else {
                            paragraph
                        },
                        row_area,
                    );
                    self.hit_map.picker_rows.push(PickerRowHit {
                        rect: row_area,
                        index: selectable_index,
                    });
                    selectable_index += 1;
                }
            }
        }
        self.render_session_picker_actions(frame, actions_row, frame.area());
    }

    /// The session picker with nothing to list: a filter that matches
    /// nothing says so; an empty directory says there are none here and
    /// offers all directories.
    fn render_session_picker_empty(&mut self, frame: &mut ratatui::Frame, inner: Rect) {
        if !self.session_search.query().trim().is_empty() || self.session_scope_all {
            frame.render_widget(
                Paragraph::new("No sessions match the filter.").style(self.theme.muted()),
                inner,
            );
            return;
        }
        let place = self
            .cwd
            .as_deref()
            .map(|cwd| {
                let home = std::env::var("HOME").ok();
                format!(
                    " ({})",
                    cookie_agent_client_state::paths::display_path(cwd, home.as_deref())
                )
            })
            .unwrap_or_default();
        let lead = format!("No sessions in this directory{place} · ");
        let link = "ctrl+a shows all directories";
        let lead_width = u16::try_from(UnicodeWidthStr::width(lead.as_str())).unwrap_or(u16::MAX);
        let link_width = u16::try_from(UnicodeWidthStr::width(link)).unwrap_or(u16::MAX);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(lead, self.theme.body()),
                    Span::styled(link, self.theme.link()),
                ]),
                Line::from(Span::styled(
                    "or type a message in the composer to start one",
                    self.theme.muted(),
                )),
            ]),
            inner,
        );
        if inner.height > 0 && lead_width.saturating_add(link_width) <= inner.width {
            self.hit_map.ux.session_empty_scope = Some(Rect::new(
                inner.x.saturating_add(lead_width),
                inner.y,
                link_width,
                1,
            ));
        }
    }

    pub(super) fn render_connect_details(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let Some(provider) = self.connect_provider.as_ref() else {
            return;
        };
        if let Some(sign_in) = &self.provider_sign_in {
            let method = cookie_agent_client_state::providers::sign_in_method(provider)
                .map_or("Sign in", |method| method.display_name.as_str());
            let mut content = format!("{}\n\n{method}\n\n", provider.display_name);
            match &sign_in.authorization_url {
                Some(url) => {
                    content.push_str("Open this address in a browser and sign in:\n\n");
                    content.push_str(url);
                    content.push_str("\n\nWaiting for the browser to return to this machine. ");
                    content.push_str(cookie_agent_client_state::providers::SIGN_IN_PASTE_HINT);
                }
                None => content.push_str("Starting the sign-in…"),
            }
            if let Some(error) = &sign_in.error {
                content.push_str(&format!("\n\nSign-in failed: {error}"));
            }
            content.push_str(if provider.durable_connection.is_some() {
                "\n\nc: copy address · paste: finish · d: disconnect · Esc: cancel"
            } else {
                "\n\nc: copy address · paste: finish · Esc: cancel"
            });
            frame.render_widget(
                Paragraph::new(content).wrap(Wrap { trim: false }).block(
                    crate::ui::panel_block()
                        .border_style(self.theme.panel_border())
                        .title(crate::ui::panel_title("Sign in")),
                ),
                area,
            );
            return;
        }
        let state = row_state(
            provider,
            &self.models,
            self.provider_operations.get(&provider.id),
        );
        let reason = provider
            .support
            .reason
            .as_ref()
            .map_or("none", |reason| reason.as_str());
        let quarantine = provider
            .quarantine
            .as_ref()
            .map_or("none".into(), |diagnostic| {
                format!("{}: {}", diagnostic.code, diagnostic.message)
            });
        let signs_in = cookie_agent_client_state::providers::sign_in_method(provider).is_some();
        let action = if let Some(ProviderOperation::InProgress(operation)) =
            self.provider_operations.get(&provider.id)
        {
            format!("{} in progress… · Esc: close", action_name(*operation))
        } else {
            match state {
                ProviderRowState::ConnectedReconnect
                    if signs_in && provider.durable_connection.is_some() =>
                {
                    "R: sign in again · D: sign out · Esc: close".into()
                }
                ProviderRowState::ConnectedReconnect if provider.durable_connection.is_some() => {
                    "R: reconnect/update · D: disconnect · Esc: close".into()
                }
                ProviderRowState::ConnectedReconnect => {
                    "R: reconnect/update · Esc: close".into()
                }
                ProviderRowState::Removed => {
                    "Removed from the current catalog; retained recipe matching permits reconnect/update. Frozen session models remain available through exact manifest rehydration. Esc: close".into()
                }
                ProviderRowState::Configured => format!(
                    "{} R: store a connection for when they are removed{} · Esc: close",
                    cookie_agent_client_state::providers::configured_in_config_note(provider),
                    if provider.durable_connection.is_some() {
                        " · D: disconnect the stored one"
                    } else {
                        ""
                    }
                ),
                ProviderRowState::Unsupported
                | ProviderRowState::Disconnected
                | ProviderRowState::ErrorRetry => "Enter: details only · Esc: close".into(),
            }
        };
        let mut content = format!(
            "{DURABLE_PROVIDER_COPY}\n\nProvider: {} ({})\nState: {:?}\nPresence: {:?}\nSupport: {:?}\nTyped reason: {reason}\nConfiguration: {:?}\nEffective auth: {:?}\nQuarantine: {quarantine}\nSetup fields: {}\nAuth methods: {}\nModels: {}",
            provider.display_name,
            provider.id,
            state,
            provider.presence,
            provider.support.state,
            provider.configuration,
            provider.effective_auth_state,
            provider.setup_fields.len(),
            provider.auth_methods.len(),
            crate::ui::provider::model_counts_summary(provider),
        );
        if let Some(url) = &provider.documentation_url {
            content.push_str(&format!("\nDocs: {url}"));
        }
        if !provider.environment.is_empty() {
            content.push_str(&format!(
                "\nCatalog env: {}",
                provider
                    .environment
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(snapshot) = self.runtime.snapshot() {
            content.push('\n');
            content.push_str(&crate::ui::provider::catalog_status_line(snapshot));
        }
        content.push_str(&format!("\n\n{action}"));
        let mut body = content
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect::<Vec<_>>();
        // A model reads by its name with its id beside it, dimmed.
        let model_line = |name: &str, id: &str, detail: Option<String>| {
            let mut spans = vec![Span::raw(format!("  {name}"))];
            if name != id {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(id.to_owned(), self.theme.internal()));
            }
            if let Some(detail) = detail {
                spans.push(Span::raw(format!(" — {detail}")));
            }
            Line::from(spans)
        };
        let models = cookie_agent_client_state::providers::provider_models(provider, &self.models);
        if !models.is_empty() {
            body.push(Line::default());
            body.push(Line::styled(
                format!("Available models ({}):", models.len()),
                self.theme.heading(),
            ));
            for model in models {
                body.push(model_line(
                    &model.display_name,
                    model.key.model_id().as_str(),
                    None,
                ));
            }
        }
        if !provider.unavailable_models.is_empty() {
            body.push(Line::default());
            body.push(Line::styled("Unavailable models:", self.theme.heading()));
            for model in &provider.unavailable_models {
                body.push(model_line(
                    model.display_name.as_str(),
                    model.id.as_str(),
                    Some(crate::ui::provider::unavailable_model_reason(model)),
                ));
            }
        }
        let block = crate::ui::panel_block()
            .border_style(self.theme.panel_border())
            .title(crate::ui::panel_title(Line::from(vec![
                Span::styled(provider.display_name.to_string(), self.theme.heading()),
                Span::raw(" "),
                Span::styled(provider.id.to_string(), self.theme.internal()),
            ])));
        let inner = block.inner(area);
        let lines = body
            .into_iter()
            .flat_map(|line| wrapped_line(line, inner.width))
            .collect::<Vec<_>>();
        let scroll = &mut self.connect_details_scroll;
        scroll.page_size = usize::from(inner.height);
        scroll.max_scroll = lines.len().saturating_sub(scroll.page_size);
        scroll.scroll = scroll.scroll.min(scroll.max_scroll);
        let block = if scroll.max_scroll > 0 {
            block.title_bottom(crate::ui::panel_title(Span::styled(
                format!(
                    "{}-{}/{} · ↑↓ PgUp/PgDn: scroll",
                    scroll.scroll + 1,
                    (scroll.scroll + scroll.page_size).min(lines.len()),
                    lines.len()
                ),
                self.theme.internal(),
            )))
        } else {
            block
        };
        frame.render_widget(
            Paragraph::new(lines)
                .scroll((u16::try_from(scroll.scroll).unwrap_or(u16::MAX), 0))
                .block(block),
            area,
        );
    }

    pub(super) fn render_connect_setup(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let Some(form) = self.provider_form.as_mut() else {
            return;
        };
        let outer = crate::ui::panel_block()
            .border_style(self.theme.panel_border())
            .title(crate::ui::panel_title("Connect provider"));
        let inner = outer.inner(area);
        frame.render_widget(outer, area);
        let auth_label = form.selected_auth().map_or_else(
            || form.auth_method.to_string(),
            |method| format!("{} ({})", method.display_name, method.id),
        );
        let focus = form.focus();
        let instructions = if form.can_disconnect {
            "Tab/Down: next · Shift-Tab/Up: previous · Enter: activate/submit · Esc: cancel · Ctrl-D: disconnect"
        } else {
            "Tab/Down: next · Shift-Tab/Up: previous · Enter: activate/submit · Esc: cancel"
        };
        let mut header = vec![
            Line::from(DURABLE_PROVIDER_COPY),
            Line::from(format!(
                "Provider: {} ({})",
                form.provider.display_name, form.provider.id
            )),
        ];
        if let Some(url) = &form.provider.documentation_url {
            header.push(Line::from(vec![
                Span::styled("Docs: ", self.theme.internal()),
                Span::styled(url.to_string(), self.theme.link()),
            ]));
        }
        if let Some(hint) =
            crate::ui::provider::env_config_hint(&form.provider, form.selected_auth())
        {
            header.push(Line::from(Span::styled(hint, self.theme.internal())));
        }
        header.push(Line::from(instructions));
        // A validation failure renders inline above the fields instead of
        // taking over the panel; editing any value clears it.
        if let Some(error) = form.error.as_deref() {
            header.push(Line::from(Span::styled(
                error.to_owned(),
                self.theme.error(),
            )));
        }
        // One spare row absorbs a wrapped line at narrow widths.
        let header_height = u16::try_from(header.len())
            .unwrap_or(u16::MAX)
            .saturating_add(1)
            .min(inner.height);
        frame.render_widget(
            Paragraph::new(header).wrap(Wrap { trim: false }),
            Rect::new(inner.x, inner.y, inner.width, header_height),
        );
        let mut y = inner.y.saturating_add(header_height);
        if form.has_auth_selector() {
            let auth_area = Rect::new(inner.x, y, inner.width, 3.min(inner.bottom() - y));
            frame.render_widget(
                Paragraph::new(format!("← {auth_label} →")).block(
                    crate::ui::panel_block()
                        .border_style(
                            self.theme
                                .input_border(focus == ProviderFormFocus::AuthMethod),
                        )
                        .title(crate::ui::panel_title(
                            "Authentication method · Left/Right/Space: change",
                        )),
                ),
                auth_area,
            );
            self.hit_map.provider_fields.push(ProviderFieldHit {
                rect: auth_area,
                text_rect: Rect::new(
                    auth_area.x.saturating_add(1),
                    auth_area.y.saturating_add(1),
                    auth_area.width.saturating_sub(2),
                    auth_area.height.saturating_sub(2),
                ),
                focus: ProviderFormFocus::AuthMethod,
            });
            y = y.saturating_add(3);
        } else {
            let height = 1.min(inner.bottom() - y);
            frame.render_widget(
                Paragraph::new(format!("Authentication method: {auth_label} · read-only")),
                Rect::new(inner.x, y, inner.width, height),
            );
            y = y.saturating_add(height);
        }
        for (index, field) in form.secrets.iter_mut().enumerate() {
            let height = 3.min(inner.bottom().saturating_sub(y));
            let field_area = Rect::new(inner.x, y, inner.width, height);
            let title = format!(
                "Credential: {} [{}]{} · {}",
                field.descriptor.display_name,
                field.descriptor.id,
                if field.descriptor.required {
                    " required"
                } else {
                    ""
                },
                field.descriptor.help
            );
            // The renderer owns the text area (minus any reserved scrollbar
            // column), so hover and cursor math follow the painted geometry.
            let rendered = input::render_masked(
                frame,
                field_area,
                &mut field.input,
                focus == ProviderFormFocus::Credential(index),
                &title,
                &self.theme,
            );
            self.hit_map.provider_fields.push(ProviderFieldHit {
                rect: field_area,
                text_rect: rendered.text_rect,
                focus: ProviderFormFocus::Credential(index),
            });
            y = y.saturating_add(height);
            let helper_height = 1.min(inner.bottom().saturating_sub(y));
            frame.render_widget(
                Paragraph::new("Credentials are verified on first use."),
                Rect::new(
                    inner.x.saturating_add(1),
                    y,
                    inner.width.saturating_sub(1),
                    helper_height,
                ),
            );
            y = y.saturating_add(helper_height);
        }
        for (index, field) in form.setup.iter_mut().enumerate() {
            let height = 3.min(inner.bottom().saturating_sub(y));
            let field_area = Rect::new(inner.x, y, inner.width, height);
            let title = format!(
                "Setup: {} [{}]{} · {}",
                field.descriptor.display_name,
                field.descriptor.id,
                if field.descriptor.required {
                    " required"
                } else {
                    ""
                },
                field.descriptor.help
            );
            let focused = focus == ProviderFormFocus::Setup(index);
            let rendered = input::render(
                frame,
                field_area,
                field.input.state_mut(),
                focused,
                title,
                // Setup fields carry their display name and help text; a
                // placeholder could read as a prefilled default.
                None,
                &self.theme,
            );
            self.hit_map.provider_fields.push(ProviderFieldHit {
                rect: field_area,
                text_rect: rendered.text_rect,
                focus: ProviderFormFocus::Setup(index),
            });
            y = y.saturating_add(height);
        }
        let submit_label = if form.reconnect {
            "Reconnect"
        } else {
            "Connect"
        };
        let buttons_height = 3.min(inner.bottom().saturating_sub(y));
        // Two compact buttons centered as one group, never a panel-wide
        // strip. Width is the label plus a one-column border each side; a
        // two-cell gutter separates the frames.
        let button_width = |text: &str| {
            (u16::try_from(text.len()).unwrap_or(u16::MAX))
                .saturating_add(4)
                .min(inner.width)
        };
        let submit_width = button_width(submit_label);
        let cancel_width = button_width("Cancel");
        let group_width = submit_width.saturating_add(2).saturating_add(cancel_width);
        let group_x = inner
            .x
            .saturating_add(inner.width.saturating_sub(group_width) / 2);
        let submit_area = Rect::new(group_x, y, submit_width, buttons_height);
        let cancel_x = group_x
            .saturating_add(submit_width)
            .saturating_add(2)
            .min(inner.right().saturating_sub(cancel_width));
        let cancel_area = Rect::new(cancel_x, y, cancel_width, buttons_height);
        let submit_style = self.theme.input_border(focus == ProviderFormFocus::Submit);
        let cancel_style = self.theme.input_border(focus == ProviderFormFocus::Cancel);
        render_connect_button(frame, submit_area, submit_label, submit_style);
        render_connect_button(frame, cancel_area, "Cancel", cancel_style);
        self.hit_map.provider_submit = Some(submit_area);
        self.hit_map.provider_cancel = Some(cancel_area);
    }

    pub(super) fn render_connect_error(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let Some(form) = self.provider_form.as_ref() else {
            return;
        };
        let error = form.error.as_deref().unwrap_or("Unknown connect error.");
        let content = format!(
            "{DURABLE_PROVIDER_COPY}\n\nProvider: {} ({})\nAuthentication method: {}\n\nConnect failed:\n{error}\n\nNo credentials were verified. Credentials are verified on first use.\n\nPress Esc to return to the form, edit values, and retry.",
            form.provider.display_name, form.provider.id, form.auth_method
        );
        frame.render_widget(
            Paragraph::new(content).wrap(Wrap { trim: false }).block(
                crate::ui::panel_block()
                    .border_style(self.theme.panel_border())
                    .title(crate::ui::panel_title("Provider connection error")),
            ),
            area,
        );
    }

    pub(super) fn render_disconnect_confirm(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let Some(provider) = self.connect_provider.as_ref() else {
            return;
        };
        let content = format!(
            "{DURABLE_PROVIDER_COPY}\n\nDisconnect {} ({})?\nThis removes both stored public setup and stored credentials. Authored configuration is unchanged.\n\nPress Enter/Y to disconnect or Esc/N to cancel.",
            provider.display_name, provider.id
        );
        frame.render_widget(
            Paragraph::new(content).wrap(Wrap { trim: false }).block(
                crate::ui::panel_block()
                    .border_style(self.theme.panel_border())
                    .title(crate::ui::panel_title("Confirm provider disconnect")),
            ),
            area,
        );
    }

    pub(in crate::ui) fn render_command_palette(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.clamp_palette_selection();
        let labels = self.palette_list_labels();
        // The agent's commands follow cookie's, each with its badge.
        let own = self.palette_commands().len();
        let commands = self.palette_commands();
        let badged = labels
            .iter()
            .enumerate()
            .map(|(index, label)| crate::ui::slash::PaletteRow {
                label: label.clone(),
                badge: (index >= own).then_some("agent"),
                keys: commands
                    .get(index)
                    .and_then(|spec| crate::ui::keymap::command_keys(spec.name)),
            })
            .collect::<Vec<_>>();
        let detail = self.palette_skill_detail();
        let Some(mut palette) = self.palette.take() else {
            return;
        };
        let theme = &self.theme;
        let (painted, rows) = match palette.steps.last_mut() {
            None => {
                let rows = crate::ui::slash::render_badged_list(
                    frame,
                    area,
                    crate::ui::slash::ListChrome {
                        title: if palette.search.as_str().trim().is_empty() {
                            "Commands · recent first"
                        } else {
                            "Commands"
                        },
                        hint: "↑↓ move · enter: choose · esc: close",
                        empty_message: "No matching commands",
                        detail: None,
                    },
                    Some((
                        &mut palette.search,
                        "Filter commands… (/ here types a literal /)",
                    )),
                    badged,
                    &mut palette.list,
                    theme,
                );
                (area, rows)
            }
            Some(PaletteStep::EventLevel { list }) => {
                let rows = crate::ui::slash::render_list(
                    frame,
                    area,
                    crate::ui::slash::ListChrome {
                        title: "Event filter",
                        hint: "↑↓ move · enter: apply · esc: back",
                        empty_message: "",
                        detail: None,
                    },
                    None,
                    labels,
                    list,
                    theme,
                );
                (area, rows)
            }
            Some(PaletteStep::Skills { search, list }) => {
                let rows = crate::ui::slash::render_list(
                    frame,
                    area,
                    crate::ui::slash::ListChrome {
                        title: "Skills",
                        hint: "↑↓ move · enter: run · space: on/off · esc: back",
                        empty_message: "No matching skills",
                        detail,
                    },
                    Some((search, "Filter skills…")),
                    labels,
                    list,
                    theme,
                );
                (area, rows)
            }
            Some(PaletteStep::Text { target, input }) => {
                let (title, placeholder, hint) = match target {
                    TextTarget::GoalObjective => (
                        "Goal".to_owned(),
                        "Enter the goal objective…".to_owned(),
                        "enter: set goal · esc: back",
                    ),
                    TextTarget::CompactFocus => (
                        "Compact".to_owned(),
                        "Optional focus to emphasize; enter alone compacts".to_owned(),
                        "enter: compact · esc: back",
                    ),
                    TextTarget::SessionTitle { .. } => (
                        "Rename session".to_owned(),
                        "The session's title; empty for the automatic one".to_owned(),
                        crate::ui::app::session_rename::TITLE_HINT,
                    ),
                    TextTarget::AttachPath { accepts } => (
                        "Attach".to_owned(),
                        format!("Path of the file to attach ({accepts})"),
                        "enter: attach · esc: back",
                    ),
                    TextTarget::AgentCommand { name, hint } => (
                        format!(
                            "{} (the agent's command)",
                            cookie_agent_client_state::acp::command_label(name)
                        ),
                        hint.as_deref().map_or_else(
                            || "Input (optional)".to_owned(),
                            |hint| format!("Input: {hint}"),
                        ),
                        "enter: send to the agent · esc: back",
                    ),
                    TextTarget::SkillArguments { name, hint } => (
                        format!("/{name}"),
                        hint.as_deref().map_or_else(
                            || "Arguments (optional)".to_owned(),
                            |hint| format!("Arguments: {hint}"),
                        ),
                        "enter: run skill · esc: back",
                    ),
                };
                let painted = crate::ui::slash::render_text(
                    frame,
                    area,
                    &title,
                    &placeholder,
                    hint,
                    input,
                    theme,
                );
                (painted, Vec::new())
            }
        };
        self.palette = Some(palette);
        self.hit_map.palette = Some(painted);
        self.hit_map.palette_rows = rows
            .into_iter()
            .map(|(rect, index)| PaletteRowHit { rect, index })
            .collect();
    }
}

/// Marks the cells a joined emoji (`👩‍💻`, `👍🏽`, `🏳️‍🌈`) may spill over as
/// always-redrawn. The buffer gives such a grapheme two cells, but a terminal
/// without grapheme clustering draws each of its parts, so it runs over the
/// cells after it; the diff never resends those while they are unchanged, and
/// the spill lingers. Resent every frame at explicit positions, they clip the
/// emoji back to the two cells the layout reserved: on such terminals it may
/// lose its tail, but the text beside it stays put. Only emoji sequences are
/// fenced — CJK is wide on every terminal and never spills.
fn fence_emoji_spill(buffer: &mut ratatui::buffer::Buffer) {
    use ratatui::buffer::{CellDiffOption, CellWidth};
    use unicode_properties::UnicodeEmoji;
    use unicode_width::UnicodeWidthChar;

    let width = usize::from(buffer.area.width);
    if width == 0 {
        return;
    }
    let mut fences = Vec::new();
    for (index, cell) in buffer.content.iter().enumerate() {
        let symbol = cell.symbol();
        if symbol.chars().nth(1).is_none() || !symbol.chars().any(UnicodeEmoji::is_emoji_char) {
            continue;
        }
        // The widest the terminal may draw it: every part on its own, a
        // presentation selector widening the part before it, and one more
        // cell for a wide part straddling the fence's end.
        let spill = symbol
            .chars()
            .map(|character| character.width().unwrap_or(0))
            .sum::<usize>()
            + symbol.matches('\u{FE0F}').count()
            + 1;
        // The fence stops at the row's end: a spill that autowraps onto the
        // next row is rare enough to leave alone.
        let row_end = (index / width + 1) * width;
        let start = (index + usize::from(cell.cell_width().max(1))).min(row_end);
        let end = (index + spill).min(row_end);
        if start < end {
            fences.push(start..end);
        }
    }
    for range in fences {
        for cell in &mut buffer.content[range] {
            if matches!(cell.diff_option, CellDiffOption::None) {
                cell.set_diff_option(CellDiffOption::AlwaysUpdate);
            }
        }
    }
}

/// One runtime the bottom bar names.
struct RuntimeLabelEntry {
    runtime_id: String,
    /// The attachment name, once known.
    name: Option<String>,
    workspace: Option<String>,
    /// The home directory the runtime reported, which its workspace shows
    /// under as `~/…`.
    home: Option<String>,
}

impl App {
    /// The bottom bar's runtime label: the runtimes the selected session, or
    /// the new-session draft, attaches besides `global`. With exactly one,
    /// its runtime ID and workspace (`labpc · ~/repo`); with several, their
    /// attachment names. `global` alone, `no runtimes`, or `no workspace` with neither
    /// a session nor a draft.
    fn runtime_label(&self) -> String {
        let project_defaults = self
            .draft_project
            .as_ref()
            .and_then(|project| project.defaults.as_ref())
            .filter(|defaults| cookie_agent_client_state::projects::defaults_attach(defaults));
        let entries = if self.new_session_draft.is_some() {
            match (&self.draft_runtimes, project_defaults) {
                (Some(entries), _) => entries
                    .iter()
                    .map(|entry| RuntimeLabelEntry {
                        runtime_id: entry.request.runtime.to_string(),
                        name: match &entry.opened {
                            Some(Ok(instance)) => {
                                instance.attachment_name.as_ref().map(ToString::to_string)
                            }
                            _ => None,
                        },
                        workspace: entry.workspace().map(str::to_owned),
                        home: self.home_of(entry.request.runtime.as_str()),
                    })
                    .collect::<Vec<_>>(),
                // A project whose defaults name attachments: the daemon
                // attaches them when the session is created.
                (None, Some(defaults)) => defaults
                    .global
                    .then(|| RuntimeLabelEntry {
                        runtime_id: cookie_agent_protocol::RuntimeId::GLOBAL.to_owned(),
                        name: None,
                        workspace: None,
                        home: None,
                    })
                    .into_iter()
                    .chain(defaults.runtimes.iter().map(|runtime| RuntimeLabelEntry {
                        runtime_id: runtime.runtime_id.to_string(),
                        name: None,
                        workspace: runtime.workspace.clone(),
                        home: self.home_of(runtime.runtime_id.as_str()),
                    }))
                    .collect(),
                (None, None) => std::iter::once(RuntimeLabelEntry {
                    runtime_id: cookie_agent_protocol::RuntimeId::GLOBAL.to_owned(),
                    name: None,
                    workspace: None,
                    home: None,
                })
                .chain(
                    self.default_coding_runtime()
                        .map(|request| RuntimeLabelEntry {
                            home: self.home_of(request.runtime.as_str()),
                            runtime_id: request.runtime.to_string(),
                            name: None,
                            workspace: request.workspace,
                        }),
                )
                .collect(),
            }
        } else {
            let Some(state) = self
                .selected
                .and_then(|session_id| self.store.sessions.get(&session_id))
            else {
                return "no workspace".into();
            };
            state
                .runtime_attachments
                .attachments()
                .iter()
                .map(|attachment| RuntimeLabelEntry {
                    runtime_id: attachment.runtime_id.to_string(),
                    name: Some(attachment.name.to_string()),
                    workspace: attachment.workspace.clone(),
                    home: self.home_of(attachment.runtime_id.as_str()),
                })
                .collect()
        };
        runtime_label(&entries)
    }

    /// The home directory the runtime `runtime_id` reported.
    fn home_of(&self, runtime_id: &str) -> Option<String> {
        self.runtime_homes.get_str(runtime_id).map(str::to_owned)
    }
}

fn runtime_label(entries: &[RuntimeLabelEntry]) -> String {
    let attached = entries
        .iter()
        .filter(|entry| entry.runtime_id != cookie_agent_protocol::RuntimeId::GLOBAL)
        .collect::<Vec<_>>();
    match attached.as_slice() {
        [] if entries.is_empty() => "no runtimes".into(),
        [] => cookie_agent_protocol::RuntimeId::GLOBAL.into(),
        [only] => match &only.workspace {
            Some(workspace) => format!(
                "{} · {}",
                only.runtime_id,
                cookie_agent_client_state::paths::display_path(workspace, only.home.as_deref())
            ),
            None => only.runtime_id.clone(),
        },
        several => several
            .iter()
            .map(|entry| entry.name.as_deref().unwrap_or(&entry.runtime_id))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

#[cfg(test)]
mod runtime_label_tests {
    use super::{RuntimeLabelEntry, runtime_label};

    fn entry(runtime_id: &str, name: Option<&str>, workspace: Option<&str>) -> RuntimeLabelEntry {
        RuntimeLabelEntry {
            runtime_id: runtime_id.into(),
            name: name.map(str::to_owned),
            workspace: workspace.map(str::to_owned),
            home: None,
        }
    }

    #[test]
    fn one_runtime_shows_its_workspace_and_several_show_their_names() {
        let global = || entry("global", Some("global"), None);
        assert_eq!(
            runtime_label(&[
                global(),
                entry("labpc", Some("labpc_api"), Some("/srv/api"))
            ]),
            "labpc · /srv/api"
        );
        assert_eq!(
            runtime_label(&[entry("computer", Some("computer"), None)]),
            "computer"
        );
        // A workspace shows under the home its own runtime reported, never
        // this client's.
        let at_home = |home: Option<&str>| RuntimeLabelEntry {
            home: home.map(str::to_owned),
            ..entry("labpc", Some("labpc_api"), Some("/home/lab/api"))
        };
        assert_eq!(
            runtime_label(&[global(), at_home(Some("/home/lab"))]),
            "labpc · ~/api"
        );
        assert_eq!(
            runtime_label(&[global(), at_home(Some("/home/ada"))]),
            "labpc · /home/lab/api"
        );
        assert_eq!(
            runtime_label(&[global(), at_home(None)]),
            "labpc · /home/lab/api"
        );
        assert_eq!(
            runtime_label(&[
                global(),
                entry("local", Some("local_web"), Some("/srv/web")),
                entry("labpc", None, Some("~/api")),
            ]),
            "local_web, labpc"
        );
        assert_eq!(runtime_label(&[global()]), "global");
        assert_eq!(runtime_label(&[]), "no runtimes");
    }
}

#[cfg(test)]
mod emoji_width_tests {
    use ratatui::{buffer::Buffer, layout::Rect, style::Style};

    #[test]
    fn cells_after_a_joined_emoji_are_resent_even_when_unchanged() {
        let mut previous = Buffer::empty(Rect::new(0, 0, 8, 2));
        previous.set_string(0, 0, "👩‍💻abcdef", Style::default());
        previous.set_string(0, 1, "界abcdef", Style::default());
        let mut next = previous.clone();
        super::fence_emoji_spill(&mut next);
        // `👩` and `💻` drawn apart take four cells, plus one for a straddling
        // part: columns 2..5 are fenced. The CJK row, wide everywhere, is not.
        let resent = previous
            .diff(&next)
            .into_iter()
            .map(|(x, y, _)| (x, y))
            .collect::<Vec<_>>();
        assert_eq!(resent, [(2, 0), (3, 0), (4, 0)]);
    }
}

/// A parent's fold line in the Agents panel, at its children's indent:
/// `3 idle · 1 archived · show`, or `· hide` once open.
fn tree_fold_text(depth: usize, fold: crate::ui::pickers::TreeFold) -> String {
    let mut parts = Vec::new();
    if fold.idle > 0 {
        parts.push(format!("{} idle", fold.idle));
    }
    if fold.archived > 0 {
        parts.push(format!("{} archived", fold.archived));
    }
    parts.push(if fold.open { "hide" } else { "show" }.to_owned());
    // Under its siblings' agent names: past their indent, expand marker,
    // and status cell.
    format!(
        "{}     {}",
        "  ".repeat(depth.saturating_sub(1)),
        parts.join(" · ")
    )
}
