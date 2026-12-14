//! Command palette and agent/model/session picker handling.

use super::*;

use super::acp::agent_command_label;

/// The exact `Agent • Model[Variant]` draft-selection title form.
pub(super) fn draft_title(draft: &RunSelection) -> String {
    // An ACP agent chooses its own model: its synthetic one names nothing.
    if cookie_agent_client_state::acp::is_acp_model(&draft.model) {
        return draft.agent.to_string();
    }
    let variant = draft
        .model
        .variant
        .as_ref()
        .map_or_else(|| "base".to_owned(), |variant| variant.to_string());
    format!("{} • {}[{}]", draft.agent, draft.model.model, variant)
}

pub(super) fn agent_picker_row(
    agent: &AgentDescriptor,
    attached: &[cookie_agent_protocol::RuntimeId],
    runtime: Option<&cookie_agent_protocol::RuntimeId>,
    width: usize,
    selected: bool,
    theme: &Theme,
) -> Line<'static> {
    // An agent the daemon says cannot run is marked, below the others.
    let cannot_run = !agent.runnable_as_root && agent.unavailable.is_some();
    let id = if cannot_run {
        truncate_with_ellipsis(&format!("✗ {}", agent.id), width)
    } else {
        truncate_with_ellipsis(agent.id.as_str(), width)
    };
    let id_width = UnicodeWidthStr::width(id.as_str());
    let id_style = theme.body().add_modifier(Modifier::BOLD);
    let id_style = if selected {
        id_style.patch(theme.selected())
    } else {
        id_style
    };
    // An ACP agent that cannot be picked now is dimmed.
    let pickable = cookie_agent_client_state::acp::pickable(agent, attached, runtime);
    let id_style = if pickable { id_style } else { theme.muted() };
    let mut spans = vec![Span::styled(id, id_style)];
    let mut used = id_width;
    if let Some(note) = cookie_agent_client_state::acp::runtime_note(agent, attached, runtime)
        && used < width
    {
        let note = truncate_with_ellipsis(&format!(" [{note}]"), width - used);
        used += UnicodeWidthStr::width(note.as_str());
        let style = if pickable {
            theme.internal()
        } else {
            theme.muted()
        };
        spans.push(Span::styled(
            note,
            if selected {
                style.patch(theme.selected_overlay())
            } else {
                style
            },
        ));
    }
    let id_width = used;
    if !agent.description.trim().is_empty() && id_width < width {
        let description_style = if selected {
            theme.internal().patch(theme.selected_overlay())
        } else {
            theme.internal()
        };
        let description_style = if pickable {
            description_style
        } else {
            description_style.patch(theme.muted())
        };
        spans.push(Span::styled(
            truncate_with_ellipsis(
                &format!(" {}", agent.description),
                width.saturating_sub(id_width),
            ),
            description_style,
        ));
    }
    Line::from(spans)
}

pub(super) fn model_picker_row(
    selection: &ModelSelection,
    display_name: Option<&str>,
    width: usize,
    selected: bool,
    theme: &Theme,
) -> Line<'static> {
    // The variant is chosen in its own step or with ctrl+t, not here. A
    // display name that is the key shows once.
    let canonical = selection.model.to_string();
    let Some(display_name) = display_name
        .filter(|name| cookie_agent_client_state::document_id(name, &canonical).is_some())
    else {
        let style = if selected {
            theme.body().patch(theme.selected())
        } else {
            theme.body()
        };
        return Line::from(Span::styled(
            truncate_with_ellipsis(&canonical, width),
            style,
        ));
    };

    let display = truncate_with_ellipsis(display_name, width);
    let display_width = UnicodeWidthStr::width(display.as_str());
    let display_style = theme.body().add_modifier(Modifier::BOLD);
    let display_style = if selected {
        display_style.patch(theme.selected())
    } else {
        display_style
    };
    let mut spans = vec![Span::styled(display, display_style)];
    if display_width < width {
        let key_style = if selected {
            theme.internal().patch(theme.selected_overlay())
        } else {
            theme.internal()
        };
        spans.push(Span::styled(
            truncate_with_ellipsis(&format!(" {canonical}"), width - display_width),
            key_style,
        ));
    }
    Line::from(spans)
}

/// A picker row for a variant or an ACP option value: its name and
/// `suffix` (` (default)`, ` (current)`), then, dimmed, the ID an agent
/// document's `models` entry writes for it, unless the name is that ID. The
/// ID is truncated first.
pub(super) fn document_id_row(
    name: &str,
    suffix: &str,
    id: &str,
    width: usize,
    selected: bool,
    theme: &Theme,
) -> Line<'static> {
    let label = truncate_with_ellipsis(&format!("{name}{suffix}"), width);
    let label_width = UnicodeWidthStr::width(label.as_str());
    let label_style = if selected {
        theme.body().patch(theme.selected())
    } else {
        theme.body()
    };
    let mut spans = vec![Span::styled(label, label_style)];
    if let Some(id) = cookie_agent_client_state::document_id(name, id)
        && label_width + 1 < width
    {
        let id_style = if selected {
            theme.internal().patch(theme.selected_overlay())
        } else {
            theme.internal()
        };
        spans.push(Span::styled(
            truncate_with_ellipsis(&format!(" {id}"), width - label_width),
            id_style,
        ));
    }
    Line::from(spans)
}

/// Whether a key edited a palette field's text (as opposed to moving the
/// cursor or doing nothing).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineEdit {
    Changed,
    Unchanged,
}

/// Single-line editing shared by every palette field.
fn edit_line(input: &mut InputState, key: KeyEvent) -> LineEdit {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Backspace if ctrl => input.delete_word_left(),
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete if ctrl => input.delete_word_right(),
        KeyCode::Delete => input.delete(),
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
            input.set_buffer(String::new());
        }
        KeyCode::Char(character) if is_printable_key(key) => input.insert(character),
        code => {
            match code {
                KeyCode::Left if ctrl => input.move_word_left(),
                KeyCode::Left => input.move_left(),
                KeyCode::Right if ctrl => input.move_word_right(),
                KeyCode::Right => input.move_right(),
                KeyCode::Home => input.move_buffer_home(),
                KeyCode::End => input.move_buffer_end(),
                KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                    input.move_buffer_home();
                }
                KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                    input.move_buffer_end();
                }
                _ => {}
            }
            return LineEdit::Unchanged;
        }
    }
    LineEdit::Changed
}

fn skill_label(
    skill: &cookie_agent_protocol::SkillDescriptor,
    state: Option<&cookie_agent_protocol::SessionSkill>,
) -> String {
    let switch = match state.map(|state| state.state) {
        Some(cookie_agent_protocol::SkillState::Off) => "○ off  ",
        Some(cookie_agent_protocol::SkillState::On) => "● on   ",
        None => "",
    };
    let hint = skill
        .argument_hint
        .as_deref()
        .map_or(String::new(), |hint| format!(" {hint}"));
    let official = if skill.source == cookie_agent_protocol::SkillSource::Official {
        " (official)"
    } else {
        ""
    };
    format!(
        "{switch}/{}{}{official} — {}",
        skill.name, hint, skill.description
    )
}

/// Who set a skill's or a group's state, for the details line.
pub(in crate::ui) fn layer_label(layer: cookie_agent_protocol::ExposureLayer) -> &'static str {
    match layer {
        cookie_agent_protocol::ExposureLayer::Default => "default",
        cookie_agent_protocol::ExposureLayer::Agent => "set by the agent",
        cookie_agent_protocol::ExposureLayer::Project => "from the project",
        cookie_agent_protocol::ExposureLayer::Session => "set for this session",
    }
}

/// What Enter on the palette's current step acts on, captured before any
/// state changes.
enum PaletteSubmit {
    Command,
    EventLevel,
    Skill,
    Text(TextTarget, String),
}

impl App {
    pub(in crate::ui) fn command_palette_visible(&self) -> bool {
        self.palette.is_some()
    }

    /// Open the palette on an empty command search. The composer draft is
    /// left exactly as it was.
    pub(in crate::ui) fn open_command_palette(&mut self) {
        self.palette = Some(CommandPalette::new());
    }

    pub(in crate::ui) fn close_command_palette(&mut self) {
        self.palette = None;
    }

    pub(super) fn push_palette_step(&mut self, step: PaletteStep) {
        if let Some(palette) = self.palette.as_mut() {
            palette.steps.push(step);
        }
    }

    fn palette_step(&self) -> Option<&PaletteStep> {
        self.palette
            .as_ref()
            .and_then(|palette| palette.steps.last())
    }

    /// Commands matching the palette's search, best match first.
    pub(in crate::ui) fn palette_commands(&self) -> Vec<&'static CommandSpec> {
        let Some(palette) = &self.palette else {
            return Vec::new();
        };
        crate::ui::slash::entries_with_recent(palette.search.as_str(), &self.ux.recent_commands)
            .into_iter()
            .filter(|spec| self.command_is_available(spec))
            .collect()
    }

    /// User-invocable skills matching the skills step's search: name
    /// matches rank by exactness, then description-only matches.
    pub(in crate::ui) fn palette_skills(&self) -> Vec<&cookie_agent_protocol::SkillDescriptor> {
        let Some(PaletteStep::Skills { search, .. }) = self.palette_step() else {
            return Vec::new();
        };
        let query = crate::ui::slash::normalized_query(search.as_str());
        let mut ranked = self
            .skills
            .iter()
            .filter(|skill| skill.precedence_winner && skill.user_invocable)
            .filter_map(|skill| {
                crate::ui::slash::match_rank([skill.name.as_str()], &query)
                    .or_else(|| {
                        skill
                            .description
                            .to_lowercase()
                            .contains(&query)
                            .then_some(3)
                    })
                    .map(|rank| (rank, skill))
            })
            .collect::<Vec<_>>();
        ranked.sort_by_key(|(rank, _)| *rank);
        ranked.into_iter().map(|(_, skill)| skill).collect()
    }

    fn palette_list_len(&self) -> usize {
        match self.palette_step() {
            None => self.palette_commands().len() + self.palette_agent_commands().len(),
            Some(PaletteStep::EventLevel { .. }) => EVENT_LEVELS.len(),
            Some(PaletteStep::Skills { .. }) => self.palette_skills().len(),
            Some(PaletteStep::Text { .. }) => 0,
        }
    }

    /// Row labels of the current list step; empty for a text step.
    pub(in crate::ui) fn palette_list_labels(&self) -> Vec<String> {
        match self.palette_step() {
            None => self
                .palette_commands()
                .iter()
                .map(|spec| spec.label())
                .chain(
                    self.palette_agent_commands()
                        .iter()
                        .map(agent_command_label),
                )
                .collect(),
            Some(PaletteStep::EventLevel { .. }) => EVENT_LEVELS
                .iter()
                .map(|level| {
                    if *level == self.tui_config.minimum_event_level {
                        format!("{} (current)", level.name())
                    } else {
                        level.name().to_owned()
                    }
                })
                .collect(),
            Some(PaletteStep::Skills { .. }) => self
                .palette_skills()
                .into_iter()
                .map(|skill| skill_label(skill, self.session_skill(&skill.name)))
                .collect(),
            Some(PaletteStep::Text { .. }) => Vec::new(),
        }
    }

    /// The session's state of the skill `name`, as `session.tools.get`
    /// last read it.
    fn session_skill(&self, name: &str) -> Option<&cookie_agent_protocol::SessionSkill> {
        self.session_tools.as_ref().and_then(|tools| {
            tools
                .skills
                .iter()
                .find(|skill| skill.name == name && !skill.shadowed)
        })
    }

    /// Source, state, and location of the highlighted skill.
    pub(in crate::ui) fn palette_skill_detail(&self) -> Option<String> {
        let Some(PaletteStep::Skills { list, .. }) = self.palette_step() else {
            return None;
        };
        let skills = self.palette_skills();
        let skill = skills.get(list.selected()?)?;
        let state = self
            .session_skill(&skill.name)
            .map_or(String::new(), |state| {
                format!(
                    " · {} for the agent, {}",
                    if state.state == cookie_agent_protocol::SkillState::On {
                        "on"
                    } else {
                        "off"
                    },
                    layer_label(state.layer)
                )
            });
        Some(format!(
            "{}{state} · {}",
            cookie_agent_client_state::onboarding::skill_origin(skill),
            skill.location
        ))
    }

    /// Switches the highlighted skill on or off for the agent in the
    /// selected session; it can still be run either way.
    async fn toggle_palette_skill(&mut self) {
        let Some(PaletteStep::Skills { list, .. }) = self.palette_step() else {
            return;
        };
        let Some(name) = list.selected().and_then(|index| {
            self.palette_skills()
                .get(index)
                .map(|skill| skill.name.clone())
        }) else {
            return;
        };
        let (Some(session_id), Some(tools)) = (self.selected, self.session_tools.as_ref()) else {
            self.status = "this daemon does not switch skills".into();
            return;
        };
        let Some(state) = self.session_skill(&name).cloned() else {
            return;
        };
        let next = if state.state == cookie_agent_protocol::SkillState::On {
            cookie_agent_protocol::SkillState::Off
        } else {
            cookie_agent_protocol::SkillState::On
        };
        let exposure = cookie_agent_client_state::exposure::with_skill(
            tools.exposure.clone(),
            &name,
            Some(next),
            state.below,
        );
        match self
            .client
            .set_session_tools(cookie_agent_protocol::SessionToolsSetParams {
                session: session_id,
                exposure,
            })
            .await
        {
            Ok(result) => {
                self.session_tools = Some(result);
                self.status = format!(
                    "skill {name} {} for the agent",
                    if next == cookie_agent_protocol::SkillState::On {
                        "on"
                    } else {
                        "off: you can still run it"
                    }
                );
            }
            Err(error) => self.show_error(format!("skill not switched: {error}")),
        }
    }

    pub(in crate::ui) fn clamp_palette_selection(&mut self) {
        let len = self.palette_list_len();
        if let Some(list) = self.palette.as_mut().and_then(CommandPalette::active_list) {
            list.select((len > 0).then(|| list.selected().unwrap_or(0).min(len - 1)));
        }
    }

    pub(in crate::ui) fn move_palette_selection(&mut self, up: bool) {
        let len = self.palette_list_len();
        if let Some(list) = self.palette.as_mut().and_then(CommandPalette::active_list) {
            move_selection(list, len, up);
        }
    }

    pub(in crate::ui) async fn handle_palette_key(&mut self, key: KeyEvent) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        // Palette fields are single-line; newline chords do nothing.
        if is_newline_key(key) {
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.last_escape = None;
                if palette.steps.pop().is_some() {
                    self.clamp_palette_selection();
                } else {
                    self.close_command_palette();
                }
                return;
            }
            KeyCode::Enter => {
                let index = palette.active_list().and_then(|list| list.selected());
                self.submit_palette_step(index).await;
                return;
            }
            KeyCode::Up | KeyCode::Down if palette.active_list().is_some() => {
                self.move_palette_selection(key.code == KeyCode::Up);
                return;
            }
            // Skill names hold no spaces: space switches the highlighted
            // skill on or off.
            KeyCode::Char(' ')
                if is_printable_key(key)
                    && matches!(palette.steps.last(), Some(PaletteStep::Skills { .. })) =>
            {
                self.toggle_palette_skill().await;
                return;
            }
            // `/` in an empty command search is the way to start a prompt
            // with a literal slash.
            KeyCode::Char('/')
                if is_printable_key(key)
                    && palette.steps.is_empty()
                    && palette.search.as_str().is_empty() =>
            {
                self.close_command_palette();
                self.mutate_input(|input| input.insert('/'));
                return;
            }
            _ => {}
        }
        let Some(input) = palette.active_input() else {
            return;
        };
        if edit_line(input, key) == LineEdit::Changed {
            // A changed filter starts again from its best match.
            if let Some(list) = palette.active_list() {
                list.select(Some(0));
            }
            self.clamp_palette_selection();
        }
    }

    /// Paste into the palette's current field as a single line.
    pub(in crate::ui) fn paste_into_palette(&mut self, text: &str) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        let Some(input) = palette.active_input() else {
            return;
        };
        input.insert_text(&text.replace("\r\n", " ").replace(['\r', '\n'], " "));
        if let Some(list) = palette.active_list() {
            list.select(Some(0));
        }
        self.clamp_palette_selection();
    }

    /// Choose row `index` of the current list step, as a click does.
    pub(in crate::ui) async fn activate_palette_row(&mut self, index: usize) {
        if let Some(list) = self.palette.as_mut().and_then(CommandPalette::active_list) {
            list.select(Some(index));
        }
        self.submit_palette_step(Some(index)).await;
    }

    /// Enter on the current step: choose the highlighted row, or submit the
    /// text step's input.
    async fn submit_palette_step(&mut self, index: Option<usize>) {
        let submit = match self.palette_step() {
            None => PaletteSubmit::Command,
            Some(PaletteStep::EventLevel { .. }) => PaletteSubmit::EventLevel,
            Some(PaletteStep::Skills { .. }) => PaletteSubmit::Skill,
            Some(PaletteStep::Text { target, input }) => {
                PaletteSubmit::Text(target.clone(), input.as_str().trim().to_owned())
            }
        };
        match submit {
            PaletteSubmit::Command => {
                let commands = self.palette_commands();
                if let Some(agent_command) = index
                    .and_then(|index| index.checked_sub(commands.len()))
                    .and_then(|index| self.palette_agent_commands().get(index).cloned())
                {
                    self.choose_agent_command(agent_command);
                    return;
                }
                let Some(spec) = index.and_then(|index| commands.get(index).copied()) else {
                    self.status = "no matching command".into();
                    return;
                };
                self.ux.note_recent_command(spec.name);
                self.choose_palette_command(spec).await;
            }
            PaletteSubmit::EventLevel => {
                let Some(level) = index.and_then(|index| EVENT_LEVELS.get(index).copied()) else {
                    return;
                };
                self.close_command_palette();
                self.set_event_level(level);
            }
            PaletteSubmit::Skill => {
                let Some((name, hint)) = index.and_then(|index| {
                    self.palette_skills()
                        .get(index)
                        .map(|skill| (skill.name.clone(), skill.argument_hint.clone()))
                }) else {
                    self.status = "no matching skill".into();
                    return;
                };
                self.push_palette_step(PaletteStep::Text {
                    target: TextTarget::SkillArguments { name, hint },
                    input: InputState::default(),
                });
            }
            PaletteSubmit::Text(TextTarget::GoalObjective, objective) => {
                if objective.is_empty() {
                    self.status = "goal objective must not be empty".into();
                    return;
                }
                self.close_command_palette();
                self.run_goal_command(GoalCommand::Objective(objective));
            }
            PaletteSubmit::Text(TextTarget::CompactFocus, focus) => {
                self.close_command_palette();
                self.compact_selected_session((!focus.is_empty()).then_some(focus))
                    .await;
            }
            PaletteSubmit::Text(TextTarget::AgentCommand { name, .. }, input) => {
                self.close_command_palette();
                self.run_agent_command(&name, &input).await;
            }
            PaletteSubmit::Text(TextTarget::SkillArguments { name, .. }, args) => {
                self.close_command_palette();
                self.invoke_skill(name, args).await;
            }
            PaletteSubmit::Text(TextTarget::SessionTitle { session_id }, title) => {
                if self.submit_session_title(session_id, &title) {
                    self.close_command_palette();
                }
            }
            PaletteSubmit::Text(TextTarget::AttachPath { .. }, path) => {
                if path.trim().is_empty() {
                    self.status = "enter the path of a file to attach".into();
                    return;
                }
                self.close_command_palette();
                self.attach_file(&path).await;
            }
        }
    }

    pub(in crate::ui) async fn choose_palette_command(&mut self, spec: &'static CommandSpec) {
        match spec.action {
            PaletteAction::Run(command) => {
                self.close_command_palette();
                self.run_command(command).await;
            }
            PaletteAction::Goal => {
                // Refuse up front rather than after the objective is typed.
                if let Some(reason) = self.goal_command_blocker() {
                    self.status = reason.into();
                    return;
                }
                self.push_palette_step(PaletteStep::Text {
                    target: TextTarget::GoalObjective,
                    input: InputState::default(),
                });
            }
            PaletteAction::Attach => {
                let Some(accepted) = self.accepted_media() else {
                    self.status = "select a model before attaching a file".into();
                    return;
                };
                let accepts = if accepted.media.is_empty() {
                    format!(
                        "{} takes no files inline; any file goes up as a file",
                        accepted.model
                    )
                } else {
                    format!(
                        "{} takes {} inline; other files go up as files",
                        accepted.model,
                        accepted.kinds()
                    )
                };
                self.push_palette_step(PaletteStep::Text {
                    target: TextTarget::AttachPath { accepts },
                    input: InputState::default(),
                });
            }
            PaletteAction::Rename => {
                let arguments = self
                    .palette
                    .as_ref()
                    .and_then(|palette| {
                        crate::ui::slash::command_argument(spec, palette.search.as_str())
                    })
                    .unwrap_or_default()
                    .to_owned();
                self.run_rename_command(&arguments);
            }
            PaletteAction::Files => {
                let path = self
                    .palette
                    .as_ref()
                    .and_then(|palette| {
                        crate::ui::slash::command_argument(spec, palette.search.as_str())
                    })
                    .unwrap_or_default()
                    .to_owned();
                self.close_command_palette();
                self.open_files_panel(&path);
            }
            PaletteAction::Share => {
                let label = self
                    .palette
                    .as_ref()
                    .and_then(|palette| {
                        crate::ui::slash::command_argument(spec, palette.search.as_str())
                    })
                    .unwrap_or_default()
                    .to_owned();
                self.run_share_command(&label);
            }
            PaletteAction::Compact => self.push_palette_step(PaletteStep::Text {
                target: TextTarget::CompactFocus,
                input: InputState::default(),
            }),
            PaletteAction::Events => {
                let current = EVENT_LEVELS
                    .iter()
                    .position(|level| *level == self.tui_config.minimum_event_level);
                self.push_palette_step(PaletteStep::EventLevel {
                    list: ListState::default().with_selected(current.or(Some(0))),
                });
            }
            PaletteAction::Skills => {
                if self.load_palette_skills().await {
                    self.push_palette_step(PaletteStep::Skills {
                        search: InputState::default(),
                        list: ListState::default().with_selected(Some(0)),
                    });
                    self.clamp_palette_selection();
                }
            }
        }
    }

    /// Refresh the selected session's skills before the skills step opens.
    /// A pending new-session draft with nothing selected has no session to
    /// ask, so its root session is created first.
    async fn load_palette_skills(&mut self) -> bool {
        if self.selected.is_none()
            && let Some(selection) = self.new_session_draft.clone()
            && !self.create_root_session(selection).await
        {
            return false;
        }
        let Some(session_id) = self.selected else {
            self.status = "select a session before listing skills".into();
            return false;
        };
        match self
            .client
            .list_skills(cookie_agent_protocol::SkillsListParams {
                session: Some(session_id),
            })
            .await
        {
            Ok(result) => {
                self.skills = result.skills;
                // A daemon without tool groups has no switches.
                self.session_tools = self
                    .client
                    .get_session_tools(cookie_agent_protocol::SessionToolsGetParams {
                        session: session_id,
                    })
                    .await
                    .ok();
                true
            }
            Err(error) => {
                self.show_error(format!("list skills failed: {error}"));
                false
            }
        }
    }

    pub(in crate::ui) async fn handle_session_picker(&mut self, key: KeyEvent) {
        if self.handle_session_delete_key(key) || self.handle_session_rename_key(key) {
            return;
        }
        if key.modifiers == KeyModifiers::CONTROL {
            match key.code {
                KeyCode::Char('a') => return self.toggle_session_scope().await,
                KeyCode::Char('p') => return self.cycle_session_project_filter(),
                KeyCode::Char('d') => return self.begin_session_delete(),
                KeyCode::Char('r') => return self.begin_session_rename(),
                KeyCode::Char('k') => return self.toggle_session_read(),
                KeyCode::Char('t') => return self.toggle_session_pin(),
                KeyCode::Char('o') => return self.show_older_sessions().await,
                _ => {}
            }
        }
        let count = self.session_search_ids().len();
        if self.session_search.focus() == SearchPickerFocus::Input {
            match key.code {
                KeyCode::Esc => {
                    self.session_search.reset();
                    self.modal = Modal::None;
                }
                // One Enter opens the highlighted row; Down and Tab move
                // to the results.
                KeyCode::Enter if count > 0 => {
                    self.clamp_picker_selection();
                    self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                        .await;
                }
                KeyCode::Down | KeyCode::Tab if count > 0 => {
                    self.session_search.focus_list();
                    self.clamp_picker_selection();
                }
                KeyCode::Backspace => {
                    self.session_search.input_mut().backspace();
                    self.session_search_changed();
                }
                KeyCode::Delete => {
                    self.session_search.input_mut().delete();
                    self.session_search_changed();
                }
                KeyCode::Left => self.session_search.input_mut().move_left(),
                KeyCode::Right => self.session_search.input_mut().move_right(),
                // Ctrl+A switches directories here, so only Home goes home.
                KeyCode::Home => self.session_search.input_mut().move_buffer_home(),
                KeyCode::End | KeyCode::Char('e')
                    if key.code == KeyCode::End || key.modifiers == KeyModifiers::CONTROL =>
                {
                    self.session_search.input_mut().move_buffer_end();
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                    self.session_search.input_mut().set_buffer(String::new());
                    self.session_search_changed();
                }
                KeyCode::Char(character) if is_printable_key(key) => {
                    self.session_search.input_mut().insert(character);
                    self.session_search_changed();
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::BackTab => self.session_search.focus_input(),
            KeyCode::Up if self.picker_state.selected().unwrap_or(0) == 0 => {
                self.session_search.focus_input();
            }
            KeyCode::Up => move_picker_selection(&mut self.picker_state, count, true),
            KeyCode::Down | KeyCode::Tab => {
                move_picker_selection(&mut self.picker_state, count, false)
            }
            KeyCode::Enter => {
                self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                    .await
            }
            KeyCode::Delete => self.begin_session_delete(),
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.session_search.reset();
                self.session_search_changed();
            }
            KeyCode::Char(character) if is_printable_key(key) => {
                self.session_search.focus_input();
                self.session_search.input_mut().insert(character);
                self.session_search_changed();
            }
            _ => {}
        }
    }

    pub(in crate::ui) async fn handle_selection_picker(&mut self, key: KeyEvent) {
        let count = self.picker_entry_count();
        match key.code {
            KeyCode::Esc => {
                self.modal = Modal::None;
                self.new_session_draft = None;
            }
            KeyCode::Up => move_picker_selection(&mut self.picker_state, count, true),
            KeyCode::Down => move_picker_selection(&mut self.picker_state, count, false),
            KeyCode::Tab | KeyCode::BackTab => {
                cycle_selection(
                    &mut self.picker_state,
                    count,
                    agent_cycle_backward(key).unwrap_or(false),
                );
            }
            KeyCode::Enter => {
                self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                    .await
            }
            _ => {}
        }
    }

    /// Close the model flow after a completed choice. Unlike the picker's
    /// Esc, this keeps any pending new-session draft the choice just edited.
    fn finish_model_choice(&mut self) {
        self.model_search.reset();
        self.model_then_variant = false;
        self.variant_step_model = None;
        self.modal = Modal::None;
    }

    /// Variants offered by `/model`'s variant step.
    pub(super) fn variant_step_options(&self) -> Vec<Option<VariantId>> {
        self.variant_step_model
            .as_ref()
            // A refresh can remove the model while the variant step is
            // open. Never apply its variant to the draft's other model.
            .filter(|model| self.draft_models().iter().any(|row| &row.model == *model))
            .map(|model| self.variants_for(model))
            .unwrap_or_default()
    }

    /// The variant to highlight first: the draft's own when it already uses
    /// `model`, otherwise the model's default.
    fn preferred_variant(&self, model: &ModelKey) -> Option<VariantId> {
        let draft = self.new_session_draft.as_ref().or(self.draft.as_ref());
        match draft {
            Some(draft) if &draft.model.model == model => draft.model.variant.clone(),
            _ => self
                .model_descriptor(model)
                .and_then(|descriptor| descriptor.default_variant.clone()),
        }
    }

    /// The rows of the variant step: each variant's name, ` (default)` for
    /// the model's default, and its ID dimmed (`base` for the base).
    pub(super) fn variant_step_rows(&self, width: usize) -> Vec<Line<'static>> {
        let descriptor = self
            .variant_step_model
            .as_ref()
            .and_then(|model| self.model_descriptor(model));
        let default = descriptor.and_then(|descriptor| descriptor.default_variant.as_ref());
        let selected = self.picker_state.selected();
        self.variant_step_options()
            .iter()
            .enumerate()
            .map(|(index, variant)| {
                let id = variant
                    .as_ref()
                    .map_or_else(|| "base".to_owned(), ToString::to_string);
                let name = variant
                    .as_ref()
                    .and_then(|id| {
                        descriptor?
                            .variants
                            .iter()
                            .find(|candidate| &candidate.id == id)
                    })
                    .map_or_else(|| id.clone(), |candidate| candidate.display_name.clone());
                let suffix = if variant.as_ref() == default {
                    " (default)"
                } else {
                    ""
                };
                document_id_row(
                    &name,
                    suffix,
                    &id,
                    width,
                    selected == Some(index),
                    &self.theme,
                )
            })
            .collect()
    }

    /// Esc returns to the model list with its search intact; nothing was
    /// applied yet.
    pub(super) async fn handle_variant_picker_key(&mut self, key: KeyEvent) {
        let count = self.variant_step_options().len();
        match key.code {
            KeyCode::Esc => {
                let model = self.variant_step_model.take();
                let row = model.and_then(|model| {
                    self.filtered_draft_models()
                        .iter()
                        .position(|selection| selection.model == model)
                });
                self.picker_state.select(row);
                self.model_search.focus_list();
                self.modal = Modal::Models;
            }
            KeyCode::Up => move_picker_selection(&mut self.picker_state, count, true),
            KeyCode::Down => move_picker_selection(&mut self.picker_state, count, false),
            KeyCode::Enter => {
                self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                    .await
            }
            _ => {}
        }
    }

    pub(super) async fn handle_agent_picker_key(&mut self, key: KeyEvent) {
        let count = self.filtered_agent_choices().len();
        if self.agent_search.focus() == SearchPickerFocus::Input {
            match key.code {
                KeyCode::Esc => self.close_agent_picker(),
                KeyCode::Enter if count > 0 => {
                    self.clamp_picker_selection();
                    self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                        .await;
                }
                // A new session's prompt typed into the filter by mistake:
                // start the default agent with it as the first message.
                KeyCode::Enter if self.agent_filter_is_a_prompt() => {
                    self.start_new_session_with_agent_filter().await;
                }
                KeyCode::Down | KeyCode::Tab if count > 0 => {
                    self.agent_search.focus_list();
                    self.clamp_picker_selection();
                }
                KeyCode::Backspace => {
                    self.agent_search.input_mut().backspace();
                    self.agent_search_changed();
                }
                KeyCode::Delete => {
                    self.agent_search.input_mut().delete();
                    self.agent_search_changed();
                }
                KeyCode::Left => self.agent_search.input_mut().move_left(),
                KeyCode::Right => self.agent_search.input_mut().move_right(),
                KeyCode::Home | KeyCode::Char('a')
                    if key.code == KeyCode::Home || key.modifiers == KeyModifiers::CONTROL =>
                {
                    self.agent_search.input_mut().move_buffer_home();
                }
                KeyCode::End | KeyCode::Char('e')
                    if key.code == KeyCode::End || key.modifiers == KeyModifiers::CONTROL =>
                {
                    self.agent_search.input_mut().move_buffer_end();
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                    self.agent_search.input_mut().set_buffer(String::new());
                    self.agent_search_changed();
                }
                KeyCode::Char(character) if is_printable_key(key) => {
                    self.agent_search.input_mut().insert(character);
                    self.agent_search_changed();
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::BackTab => self.agent_search.focus_input(),
            KeyCode::Up if self.picker_state.selected().unwrap_or(0) == 0 => {
                self.agent_search.focus_input();
            }
            KeyCode::Up => move_picker_selection(&mut self.picker_state, count, true),
            KeyCode::Down | KeyCode::Tab => {
                move_picker_selection(&mut self.picker_state, count, false)
            }
            KeyCode::Enter => {
                self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                    .await
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.agent_search.reset();
                self.agent_search_changed();
            }
            KeyCode::Char(character) if is_printable_key(key) => {
                self.agent_search.focus_input();
                self.agent_search.input_mut().insert(character);
                self.agent_search_changed();
            }
            _ => {}
        }
    }

    pub(super) async fn handle_model_picker_key(&mut self, key: KeyEvent) {
        let count = self.filtered_draft_models().len();
        if self.model_search.focus() == SearchPickerFocus::Input {
            match key.code {
                KeyCode::Esc => self.close_model_picker(),
                KeyCode::Enter if count > 0 => {
                    self.clamp_picker_selection();
                    self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                        .await;
                }
                KeyCode::Down | KeyCode::Tab if count > 0 => {
                    self.model_search.focus_list();
                    if self.picker_state.selected().is_none() {
                        self.picker_state.select(Some(0));
                    }
                    self.clamp_picker_selection();
                }
                KeyCode::Backspace => {
                    self.model_search.input_mut().backspace();
                    self.model_search_changed();
                }
                KeyCode::Delete => {
                    self.model_search.input_mut().delete();
                    self.model_search_changed();
                }
                KeyCode::Left => self.model_search.input_mut().move_left(),
                KeyCode::Right => self.model_search.input_mut().move_right(),
                KeyCode::Home | KeyCode::Char('a')
                    if key.code == KeyCode::Home || key.modifiers == KeyModifiers::CONTROL =>
                {
                    self.model_search.input_mut().move_buffer_home();
                }
                KeyCode::End | KeyCode::Char('e')
                    if key.code == KeyCode::End || key.modifiers == KeyModifiers::CONTROL =>
                {
                    self.model_search.input_mut().move_buffer_end();
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                    self.model_search.input_mut().set_buffer(String::new());
                    self.model_search_changed();
                }
                KeyCode::Char(character) if is_printable_key(key) => {
                    self.model_search.input_mut().insert(character);
                    self.model_search_changed();
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::BackTab => self.model_search.focus_input(),
            KeyCode::Up if self.picker_state.selected().unwrap_or(0) == 0 => {
                self.model_search.focus_input();
            }
            KeyCode::Up => move_picker_selection(&mut self.picker_state, count, true),
            KeyCode::Down | KeyCode::Tab if count > 0 && self.picker_state.selected().is_none() => {
                self.picker_state.select(Some(0));
            }
            KeyCode::Down | KeyCode::Tab => {
                move_picker_selection(&mut self.picker_state, count, false)
            }
            KeyCode::Enter => {
                if let Some(index) = self.picker_state.selected() {
                    self.choose_picker_entry(index).await;
                }
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.model_search.reset();
                self.model_search_changed();
            }
            KeyCode::Char(character) if is_printable_key(key) => {
                self.model_search.focus_input();
                self.model_search.input_mut().insert(character);
                self.model_search_changed();
            }
            _ => {}
        }
    }

    /// Whether the agent picker's filter, matching no agent, reads as the
    /// new session's first message instead: `/new`'s picker took the
    /// prompt typed after it.
    pub(in crate::ui) fn agent_filter_is_a_prompt(&self) -> bool {
        self.new_session_draft.is_some()
            && !self.agent_search.query().trim().is_empty()
            && self.filtered_agent_choices().is_empty()
            && !self.agent_picker_candidates().is_empty()
    }

    /// Starts the new session with the draft's agent (the default) and the
    /// agent filter's text as its first message.
    pub(super) async fn start_new_session_with_agent_filter(&mut self) {
        let prompt = self.agent_search.query().to_owned();
        self.agent_search.reset();
        self.modal = Modal::None;
        if !self.input.as_str().is_empty() {
            self.status = "the composer already holds a draft: the filter was not sent".into();
            return;
        }
        self.mutate_input(|input| input.insert_text(&prompt));
        self.submit_input(InputDelivery::Steer).await;
    }

    pub(in crate::ui) async fn choose_picker_entry(&mut self, index: usize) {
        match self.modal {
            Modal::Sessions => {
                if let Some(session_id) = self.session_search_ids().get(index).copied() {
                    self.modal = Modal::None;
                    self.session_search.reset();
                    self.open_session(session_id);
                }
            }
            Modal::Agents if self.agent_filter_is_a_prompt() => {
                self.start_new_session_with_agent_filter().await;
            }
            Modal::Agents => {
                if self.new_session_draft.is_none() && !self.agent_switching_allowed() {
                    self.status = self
                        .delegated_pin_reason()
                        .unwrap_or_else(|| "agent switching requires a root session".into());
                    return;
                }
                let attached = self.agent_runtimes();
                let agent = self.filtered_agent_choices().get(index).map(|choice| {
                    let host = choice.runtime.as_ref();
                    (cookie_agent_client_state::acp::pickable(choice.agent, &attached, host))
                        .then(|| (choice.agent.id.clone(), choice.runtime.clone()))
                        .ok_or_else(|| {
                            cookie_agent_client_state::acp::unpickable_reason(
                                choice.agent,
                                &attached,
                                host,
                            )
                        })
                });
                if let Some(Err(reason)) = agent {
                    self.status = reason;
                    return;
                }
                if let Some(Ok((agent, runtime))) = agent {
                    match runtime {
                        Some(runtime) => {
                            if !self.pick_agent_on(agent, runtime) {
                                return;
                            }
                        }
                        None => self.set_draft_agent(agent),
                    }
                    self.agent_search.reset();
                    self.modal = Modal::None;
                    // Agent selection only updates the client-side draft.
                    // Creation is deferred until the first prompt so the
                    // session and its first run follow one admission flow.
                }
            }
            Modal::Presets => {
                let preset = if index == 0 {
                    Some(None)
                } else {
                    self.preset_names().get(index - 1).cloned().map(Some)
                };
                if let Some(preset) = preset {
                    let preferred_agent = self
                        .new_session_draft
                        .as_ref()
                        .or(self.draft.as_ref())
                        .map(|draft| draft.agent.clone());
                    if self.new_session_draft.is_none() {
                        self.set_draft_reset_intent(true);
                    }
                    self.selected_preset = preset;
                    if self.new_session_draft.is_some() {
                        self.new_session_draft = self.draft_selection_for_preset(
                            self.selected_preset.as_deref(),
                            preferred_agent.as_ref(),
                        );
                    } else if self.watching_root_session() {
                        self.draft = self.draft_selection_for_preset(
                            self.selected_preset.as_deref(),
                            preferred_agent.as_ref(),
                        );
                    }
                    if self.draft.is_none() && self.watching_root_session() {
                        self.open_selection_modal(Modal::Agents);
                    } else {
                        self.modal = Modal::None;
                    }
                    self.status = if self.watching_root_session() {
                        self.draft_status("Draft run preset")
                    } else {
                        format!(
                            "Agent preset for the next root run and future new sessions: {}; delegated session remains pinned",
                            self.selected_preset_label()
                        )
                    };
                }
            }
            Modal::Models if self.onboarding.picking.is_some() => {
                let slot = self.onboarding.picking.expect("an onboarding choice");
                let Some(model) = self
                    .filtered_draft_models()
                    .get(index)
                    .map(|selection| selection.model.clone())
                else {
                    return;
                };
                if self.variants_for(&model).len() > 1 {
                    let preferred = self.onboarding_preferred_variant(slot, &model);
                    let row = self
                        .variants_for(&model)
                        .iter()
                        .position(|variant| *variant == preferred)
                        .unwrap_or(0);
                    self.variant_step_model = Some(model);
                    self.picker_state.select(Some(row));
                    self.modal = Modal::Variants;
                    return;
                }
                let variant = self.onboarding_preferred_variant(slot, &model);
                self.finish_onboarding_model(slot, model, variant);
            }
            Modal::Variants if self.onboarding.picking.is_some() => {
                let slot = self.onboarding.picking.expect("an onboarding choice");
                let Some(model) = self.variant_step_model.clone() else {
                    return;
                };
                let Some(variant) = self.variant_step_options().get(index).cloned() else {
                    return;
                };
                self.finish_onboarding_model(slot, model, variant);
            }
            Modal::Models => {
                if !self.model_selection_allowed() {
                    self.status = "no draft model is available for this session".into();
                    return;
                }
                let model = self
                    .filtered_draft_models()
                    .get(index)
                    .map(|selection| selection.model.clone());
                let Some(model) = model else {
                    return;
                };
                if self.model_then_variant && self.variants_for(&model).len() > 1 {
                    // Nothing is applied until the variant is chosen, so Esc
                    // from the variant step leaves the draft untouched.
                    let preferred = self.preferred_variant(&model);
                    let row = self
                        .variants_for(&model)
                        .iter()
                        .position(|variant| *variant == preferred)
                        .unwrap_or(0);
                    self.variant_step_model = Some(model);
                    self.picker_state.select(Some(row));
                    self.modal = Modal::Variants;
                    return;
                }
                self.set_draft_model(model);
                self.finish_model_choice();
            }
            Modal::Variants => {
                let Some(model) = self.variant_step_model.clone() else {
                    return;
                };
                let Some(variant) = self.variant_step_options().get(index).cloned() else {
                    return;
                };
                self.set_draft_model(model);
                self.set_draft_variant(variant);
                self.finish_model_choice();
            }
            Modal::ConnectProviders => {
                self.picker_state.select(Some(index));
                self.provider_search.focus_list();
                self.handle_connect_provider_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            Modal::ConnectDetails
            | Modal::ConnectSetup
            | Modal::ConnectError
            | Modal::DisconnectConfirm => {}
            Modal::UserMessage => self.activate_user_menu_entry(index),
            Modal::RevertConfirm
            | Modal::ForkConfirm
            | Modal::RestartConfirm
            | Modal::AttachConfirm => {}
            Modal::Mcp
            | Modal::Runtimes
            | Modal::Permissions
            | Modal::Usage
            | Modal::About
            | Modal::GoalDetail
            | Modal::Background
            | Modal::Queue
            | Modal::Plugins
            | Modal::AgentDocuments
            | Modal::Config
            | Modal::Onboarding
            | Modal::Memory
            | Modal::Cron
            | Modal::Webhooks
            | Modal::Forwards
            | Modal::Files
            | Modal::Keys
            | Modal::PermissionModes => {}
            Modal::Projects => self.choose_project_entry(index),
            Modal::AgentOptions => self.choose_agent_option(index),
            Modal::None => {}
        }
    }
}

#[cfg(test)]
mod document_id_tests {
    use super::*;

    fn text(line: &Line<'_>) -> Vec<String> {
        line.spans
            .iter()
            .map(|span| span.content.to_string())
            .collect()
    }

    #[test]
    fn a_model_row_shows_its_key_once_when_its_name_is_the_key() {
        let theme = Theme::default();
        let selection = ModelSelection {
            model: "openai/gpt-5".parse().unwrap(),
            variant: None,
        };
        let row = model_picker_row(&selection, Some("GPT-5"), 40, false, &theme);
        assert_eq!(text(&row), ["GPT-5", " openai/gpt-5"]);
        let row = model_picker_row(&selection, Some("openai/gpt-5"), 40, false, &theme);
        assert_eq!(text(&row), ["openai/gpt-5"]);
    }

    #[test]
    fn a_value_row_shows_its_id_and_truncates_it_first() {
        let theme = Theme::default();
        let row = document_id_row("Opus", " (current)", "opus", 40, false, &theme);
        assert_eq!(text(&row), ["Opus (current)", " opus"]);
        let row = document_id_row("high", "", "high", 40, false, &theme);
        assert_eq!(text(&row), ["high"]);
        let row = document_id_row("Opus", "", "claude-opus-4-1", 10, false, &theme);
        assert_eq!(text(&row), ["Opus", " clau…"]);
    }
}
