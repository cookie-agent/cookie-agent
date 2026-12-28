//! Key and pointer event dispatch for [`App`].

use super::*;

/// What the first Esc during a run says; the second stops it.
const ESC_AGAIN_TO_STOP: &str = "press esc again to stop the run";

pub(super) fn is_printable_key(key: KeyEvent) -> bool {
    key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT
}

pub(super) fn edit_credential_input(input: &mut input::CredentialInput, key: KeyEvent) {
    match key.code {
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete => input.delete(),
        KeyCode::Left => input.move_left(),
        KeyCode::Right => input.move_right(),
        KeyCode::Home => input.move_buffer_home(),
        KeyCode::End => input.move_buffer_end(),
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => input.wipe(),
        KeyCode::Char(character) if is_printable_key(key) => input.insert(character),
        _ => {}
    }
}

pub(super) fn edit_plain_input(input: &mut InputState, key: KeyEvent) {
    match key.code {
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete => input.delete(),
        KeyCode::Left => input.move_left(),
        KeyCode::Right => input.move_right(),
        KeyCode::Home => input.move_buffer_home(),
        KeyCode::End => input.move_buffer_end(),
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
            input.set_buffer(String::new())
        }
        KeyCode::Char(character) if is_printable_key(key) => input.insert(character),
        _ => {}
    }
}

pub(super) fn is_newline_key(key: KeyEvent) -> bool {
    matches!(
        (key.code, key.modifiers),
        (KeyCode::Enter, KeyModifiers::SHIFT | KeyModifiers::CONTROL)
            | (KeyCode::Char('j'), KeyModifiers::CONTROL)
    )
}

impl App {
    pub(super) async fn handle_mcp_key(&mut self, key: KeyEvent) {
        if self.mcp_panel.form.is_some() {
            if key.code == KeyCode::Esc {
                self.mcp_panel.form = None;
                return;
            }
            if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
                self.mcp_panel
                    .form
                    .as_mut()
                    .expect("form")
                    .move_focus(key.code == KeyCode::BackTab);
                return;
            }
            if matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
            ) && self.mcp_panel.form.as_ref().is_some_and(|form| {
                matches!(
                    form.focus,
                    McpFormFocus::Transport
                        | McpFormFocus::AlwaysLoad
                        | McpFormFocus::Instructions
                        | McpFormFocus::Enabled
                        | McpFormFocus::Persist
                )
            }) {
                self.mcp_panel.form.as_mut().expect("form").cycle_choice();
                return;
            }
            if key.code == KeyCode::Enter {
                self.submit_mcp_form();
                return;
            }
            if let Some(input) = self
                .mcp_panel
                .form
                .as_mut()
                .and_then(McpForm::focused_input)
            {
                edit_plain_input(input, key);
            }
            return;
        }
        if let Some(selected) = self.mcp_panel.tools {
            let tools = self.mcp_panel.selected_tools();
            match key.code {
                KeyCode::Esc => self.mcp_panel.tools = None,
                KeyCode::Up => self.mcp_panel.tools = Some(selected.saturating_sub(1)),
                KeyCode::Down => {
                    self.mcp_panel.tools = Some((selected + 1).min(tools.len().saturating_sub(1)));
                }
                KeyCode::Char(' ') | KeyCode::Enter => {
                    if let (Some((tool, filtered)), Ok(Some(server))) =
                        (tools.get(selected), self.mcp_panel.selected_editable())
                    {
                        let server = server.clone();
                        self.dispatch_mcp_tool_toggle(&server, tool, !filtered);
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(auth) = self.mcp_panel.auth.as_ref() {
            match key.code {
                KeyCode::Esc => self.dispatch_mcp_auth_cancel(auth.server.clone()),
                KeyCode::Char('c') => {
                    self.copy_to_clipboard(auth.authorization_url.clone());
                }
                _ => {}
            }
            return;
        }
        let count = self.mcp_panel.servers.len();
        match key.code {
            KeyCode::Esc => self.modal = Modal::None,
            KeyCode::Up => move_picker_selection(&mut self.mcp_panel.selection, count, true),
            KeyCode::Down => move_picker_selection(&mut self.mcp_panel.selection, count, false),
            KeyCode::Char('n') => {
                self.mcp_panel.form = Some(McpForm::add(self.mcp_panel.runtime.clone()));
            }
            KeyCode::Char('t') => {
                if self.mcp_panel.selected().is_some() {
                    self.mcp_panel.tools = Some(0);
                }
            }
            KeyCode::Char('e' | 'd' | ' ') => match self.mcp_panel.selected_editable() {
                Err(refusal) => self.status = refusal,
                Ok(None) => {}
                Ok(Some(server)) => {
                    let server = server.clone();
                    match key.code {
                        KeyCode::Char('e') => self.mcp_panel.form = Some(McpForm::edit(&server)),
                        KeyCode::Char('d') => self.dispatch_mcp_remove(&server),
                        _ => self.dispatch_mcp_toggle(&server, !server.definition.enabled),
                    }
                }
            },
            // Any runtime's server reconnects; the request goes to the
            // runtime that hosts it.
            KeyCode::Char('r') => {
                if let Some(server) = self.mcp_panel.selected() {
                    let params = McpServerReconnectParams {
                        name: server.name.clone(),
                        runtime: (!crate::ui::management::is_global(server))
                            .then(|| server.runtime_id.clone()),
                        workspace: server.workspace.clone(),
                    };
                    self.dispatch_mcp_reconnect(params);
                }
            }
            KeyCode::Char('a') => {
                if let Some(server) = self.mcp_panel.selected().cloned()
                    && server.state == McpServerState::NeedsAuth
                    && crate::ui::management::is_global(&server)
                {
                    self.dispatch_mcp_auth_begin(server.name);
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_runtime_key(&mut self, key: KeyEvent) {
        if self.runtime_panel.view == crate::ui::management::RuntimeView::Machines {
            self.handle_machine_key(key);
            return;
        }
        if let Some(choosing) = self
            .runtime_panel
            .form
            .as_ref()
            .map(|form| form.chosen.is_none())
        {
            match key.code {
                KeyCode::Esc => self.runtime_panel.back(),
                KeyCode::Up if choosing => self.runtime_panel.move_choice(true),
                KeyCode::Down if choosing => self.runtime_panel.move_choice(false),
                KeyCode::Enter if choosing => match self.runtime_panel.choose() {
                    Ok(crate::ui::management::AttachStep::Parameters) => {}
                    Ok(crate::ui::management::AttachStep::Attach(
                        runtime_id,
                        capability,
                        workspace,
                    )) => self.attach_runtime_choice(runtime_id, capability, workspace),
                    Err(error) => self.show_error(error),
                },
                KeyCode::Enter => match self.runtime_panel.attach_request() {
                    Ok((runtime_id, capability, workspace)) => {
                        self.attach_runtime_choice(runtime_id, capability, workspace);
                    }
                    Err(error) => self.show_error(error),
                },
                // The workspace field's folder picker.
                KeyCode::Char('o')
                    if !choosing && key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    let chosen = self.runtime_panel.form.as_ref().and_then(|form| {
                        form.chosen.as_ref().map(|choice| {
                            (
                                choice.runtime_id.clone(),
                                form.workspace.as_str().to_owned(),
                            )
                        })
                    });
                    if let Some((runtime, field)) = chosen {
                        if self.runtime_browses(&runtime) {
                            self.open_workspace_picker(runtime, &field);
                        } else {
                            self.show_error(format!("{runtime} cannot list its folders."));
                        }
                    }
                }
                _ => {
                    if let Some(form) = self.runtime_panel.form.as_mut() {
                        edit_plain_input(form.input_mut(), key);
                    }
                    if choosing {
                        self.runtime_panel.clamp_choice();
                    }
                }
            }
            return;
        }
        let rows = self.runtime_rows();
        if self.handle_group_key(key, &rows) {
            return;
        }
        match key.code {
            KeyCode::Esc => self.modal = Modal::None,
            KeyCode::Char('m') => {
                self.show_runtime_view(crate::ui::management::RuntimeView::Machines);
            }
            KeyCode::Up => {
                move_picker_selection(&mut self.runtime_panel.selection, rows.len(), true)
            }
            KeyCode::Down => {
                move_picker_selection(&mut self.runtime_panel.selection, rows.len(), false);
            }
            KeyCode::Char('a') => {
                if let Err(error) = self.runtime_panel.begin_attach() {
                    self.show_error(error);
                }
            }
            KeyCode::Char('d') if self.new_session_draft.is_some() => {
                if let Some(index) = self.runtime_panel.selection.selected()
                    && let Some(entries) = self.draft_runtimes.as_mut()
                    && index < entries.len()
                {
                    let entry = entries.remove(index);
                    self.status = format!(
                        "the new session will not attach runtime `{}`",
                        entry.request.runtime
                    );
                }
            }
            KeyCode::Char('r') if self.new_session_draft.is_some() => {
                if let Some(index) = self.runtime_panel.selection.selected()
                    && let Some(entry) = self
                        .draft_runtimes
                        .as_mut()
                        .and_then(|entries| entries.get_mut(index))
                {
                    entry.opened = None;
                    let entry = entry.clone();
                    self.status = format!("retrying runtime `{}`...", entry.request.runtime);
                    self.open_draft_runtime(&entry);
                }
            }
            KeyCode::Char('d') => {
                if let Some(row) = self
                    .runtime_panel
                    .selection
                    .selected()
                    .and_then(|index| rows.get(index))
                {
                    self.dispatch_runtime_detach(row.attachment.name.clone());
                }
            }
            KeyCode::Char('r') => {
                if let Some(row) = self
                    .runtime_panel
                    .selection
                    .selected()
                    .and_then(|index| rows.get(index))
                {
                    match self.runtime_panel.reconnect_request(row) {
                        Ok((runtime_id, capability, workspace)) => {
                            self.dispatch_runtime_reconnect(runtime_id, capability, workspace);
                        }
                        Err(error) => self.show_error(error),
                    }
                }
            }
            _ => {}
        }
    }

    /// The selected attachment's tool groups: Tab moves the keys to them
    /// and back; there ↑↓ pick a group, ←→ step its state, and `d` resets
    /// it to the layers below. Whether the key was theirs.
    fn handle_group_key(
        &mut self,
        key: KeyEvent,
        rows: &[crate::ui::management::RuntimeRow],
    ) -> bool {
        if self.new_session_draft.is_some() {
            return false;
        }
        let groups = self
            .runtime_panel
            .selection
            .selected()
            .and_then(|index| rows.get(index))
            .map(|row| {
                crate::ui::management::row_groups(self.session_tools.as_ref(), row)
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let Some(focus) = self.runtime_panel.group_focus.as_mut() else {
            if key.code == KeyCode::Tab && !groups.is_empty() {
                self.runtime_panel.group_focus = Some(ListState::default().with_selected(Some(0)));
                return true;
            }
            return false;
        };
        let highlighted = focus
            .selected()
            .and_then(|index| groups.get(index))
            .cloned();
        match key.code {
            KeyCode::Tab | KeyCode::Esc => self.runtime_panel.group_focus = None,
            KeyCode::Up => move_picker_selection(focus, groups.len(), true),
            KeyCode::Down => move_picker_selection(focus, groups.len(), false),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('d') => {
                let (Some(group), Some(tools)) = (highlighted, self.session_tools.as_ref()) else {
                    return true;
                };
                if group.hidden_by_permissions {
                    self.status = format!(
                        "{} is hidden by permissions: /permissions decides",
                        group.selector
                    );
                    return true;
                }
                let state = match key.code {
                    KeyCode::Char('d') => None,
                    code => Some(cookie_agent_client_state::exposure::step_group_state(
                        group.state,
                        code == KeyCode::Right,
                    )),
                };
                let exposure = cookie_agent_client_state::exposure::with_group(
                    tools.exposure.clone(),
                    group.selector.clone(),
                    state,
                    group.below,
                );
                self.write_session_tools(exposure);
            }
            _ => return false,
        }
        true
    }

    /// Keeps the highlighted tool group within the selected attachment's.
    pub(super) fn clamp_group_focus(&mut self) {
        let rows = self.runtime_rows();
        let count = self
            .runtime_panel
            .selection
            .selected()
            .and_then(|index| rows.get(index))
            .map_or(0, |row| {
                crate::ui::management::row_groups(self.session_tools.as_ref(), row).len()
            });
        if let Some(focus) = self.runtime_panel.group_focus.as_mut() {
            if count == 0 {
                self.runtime_panel.group_focus = None;
            } else {
                focus.select(Some(focus.selected().unwrap_or(0).min(count - 1)));
            }
        }
    }

    fn dispatch_runtime_reconnect(
        &mut self,
        runtime_id: cookie_agent_protocol::RuntimeId,
        capability: cookie_agent_protocol::CapabilityName,
        workspace: Option<String>,
    ) {
        self.status = format!("retrying runtime `{runtime_id}`...");
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .reconnect_runtime(cookie_agent_protocol::RuntimesReconnectParams {
                    runtime: runtime_id.clone(),
                    capability: Some(capability),
                    workspace,
                })
                .await
                .map(|result| {
                    let status = match result.instance.status {
                        cookie_agent_protocol::RuntimeInstanceStatus::Starting => "starting",
                        cookie_agent_protocol::RuntimeInstanceStatus::Ready => "ready",
                        cookie_agent_protocol::RuntimeInstanceStatus::Reconnecting => {
                            "reconnecting"
                        }
                        cookie_agent_protocol::RuntimeInstanceStatus::Failed => "failed",
                        cookie_agent_protocol::RuntimeInstanceStatus::Stopped => "stopped",
                        cookie_agent_protocol::RuntimeInstanceStatus::Unknown => "unknown",
                    };
                    format!("runtime `{runtime_id}` is {status}")
                })
                .map_err(|error| format!("retry failed: {error}"));
            let _ = updates.send(RpcUpdate::RuntimeAttachmentChanged { result });
        });
    }

    fn attach_runtime_choice(
        &mut self,
        runtime_id: cookie_agent_protocol::RuntimeId,
        capability: Option<cookie_agent_protocol::CapabilityName>,
        workspace: Option<String>,
    ) {
        if self.new_session_draft.is_some() {
            self.add_draft_runtime(cookie_agent_protocol::RuntimeAttachRequest {
                runtime: runtime_id,
                capability,
                workspace,
            });
            return;
        }
        let Some(session_id) = self.selected else {
            self.status = "select a session before attaching a runtime".into();
            return;
        };
        self.runtime_panel.form = None;
        self.status = format!("attaching runtime `{runtime_id}`...");
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .attach_runtime(cookie_agent_protocol::SessionRuntimeAttachParams {
                    session: session_id,
                    runtime: runtime_id,
                    capability,
                    workspace,
                })
                .await
                .map(|result| format!("attached runtime as `{}`", result.attachment.name))
                .map_err(|error| format!("attach failed: {error}"));
            let _ = updates.send(RpcUpdate::RuntimeAttachmentChanged { result });
        });
    }

    fn dispatch_runtime_detach(&self, name: cookie_agent_protocol::AttachmentName) {
        let Some(session_id) = self.selected else {
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .detach_runtime(cookie_agent_protocol::SessionRuntimeDetachParams {
                    session: session_id,
                    name: name.clone(),
                })
                .await
                .map(|_| format!("detached runtime `{name}`"))
                .map_err(|error| format!("detach failed: {error}"));
            let _ = updates.send(RpcUpdate::RuntimeAttachmentChanged { result });
        });
    }

    /// The workspace capability a new session attaches by default, at the
    /// client's directory: the runtime the binary chose with its
    /// capability, else `local`'s `coding`.
    pub(in crate::ui) fn default_coding_runtime(
        &self,
    ) -> Option<cookie_agent_protocol::RuntimeAttachRequest> {
        let runtime = self
            .client_runtime
            .as_deref()
            .unwrap_or(cookie_agent_protocol::RuntimeId::LOCAL);
        let capability = match (&self.client_runtime, &self.client_capability) {
            (Some(_), Some(capability)) => capability.clone(),
            _ => cookie_agent_protocol::CapabilityName::coding(),
        };
        Some(cookie_agent_protocol::RuntimeAttachRequest {
            runtime: cookie_agent_protocol::RuntimeId::new(runtime).ok()?,
            capability: Some(capability),
            workspace: self.cwd.clone(),
        })
    }

    /// Gives the new-session draft its own runtimes, starting from what
    /// `session.create` attaches by default, and opens their instances.
    pub(super) fn materialize_draft_runtimes(&mut self) {
        if self.draft_runtimes.is_some() {
            return;
        }
        self.draft_runtimes = Some(Vec::new());
        let global =
            cookie_agent_protocol::RuntimeId::new(cookie_agent_protocol::RuntimeId::GLOBAL)
                .ok()
                .map(|runtime_id| cookie_agent_protocol::RuntimeAttachRequest {
                    capability: Some(cookie_agent_protocol::default_capability(&runtime_id)),
                    runtime: runtime_id,
                    workspace: None,
                });
        for request in global.into_iter().chain(self.default_coding_runtime()) {
            let entry = self.push_draft_runtime(request);
            // `global` is always running; opening it would only retry its
            // MCP servers.
            if !entry.is_global() {
                self.open_draft_runtime(&entry);
            }
        }
    }

    fn push_draft_runtime(
        &mut self,
        request: cookie_agent_protocol::RuntimeAttachRequest,
    ) -> crate::ui::management::DraftRuntime {
        self.next_draft_runtime += 1;
        let entry = crate::ui::management::DraftRuntime {
            id: self.next_draft_runtime,
            request,
            opened: None,
        };
        self.draft_runtimes
            .get_or_insert_with(Vec::new)
            .push(entry.clone());
        entry
    }

    fn add_draft_runtime(&mut self, request: cookie_agent_protocol::RuntimeAttachRequest) {
        self.materialize_draft_runtimes();
        if self
            .draft_runtimes
            .iter()
            .flatten()
            .any(|entry| entry.same_instance(&request))
        {
            self.status = format!(
                "the new session already attaches runtime `{}` there",
                request.runtime
            );
            return;
        }
        self.runtime_panel.form = None;
        self.status = format!("opening runtime `{}`...", request.runtime);
        let entry = self.push_draft_runtime(request);
        self.open_draft_runtime(&entry);
    }

    /// Opens (or retries) the instance of a draft runtime, so the panel
    /// shows its status before the session attaches it.
    fn open_draft_runtime(&self, entry: &crate::ui::management::DraftRuntime) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        let (id, request) = (entry.id, entry.request.clone());
        self.spawn_rpc(async move {
            let result = client
                .reconnect_runtime(cookie_agent_protocol::RuntimesReconnectParams {
                    runtime: request.runtime,
                    capability: request.capability,
                    workspace: request.workspace,
                })
                .await
                .map(|result| result.instance)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::DraftRuntimeOpened { id, result });
        });
    }

    /// Records what opening draft runtime `id` answered. An instance that
    /// turns out to be one the draft already attaches, under another
    /// spelling of its workspace, leaves the draft.
    pub(super) fn install_draft_runtime(
        &mut self,
        id: u64,
        result: Result<cookie_agent_protocol::RuntimeInstanceInfo, String>,
    ) {
        let Some(entries) = self.draft_runtimes.as_mut() else {
            return;
        };
        let Some(index) = entries.iter().position(|entry| entry.id == id) else {
            return;
        };
        let runtime_id = entries[index].request.runtime.clone();
        if let Ok(instance) = &result {
            let request = cookie_agent_protocol::RuntimeAttachRequest {
                runtime: instance.runtime_id.clone(),
                capability: Some(instance.capability.clone()),
                workspace: instance.workspace.clone(),
            };
            if entries
                .iter()
                .enumerate()
                .any(|(other, entry)| other != index && entry.same_instance(&request))
            {
                entries.remove(index);
                self.status =
                    format!("the new session already attaches runtime `{runtime_id}` there");
                return;
            }
        }
        let failure = result
            .as_ref()
            .err()
            .map(|error| format!("runtime `{runtime_id}` cannot start: {error}"));
        entries[index].opened = Some(result);
        if let Some(failure) = failure {
            self.show_error(failure);
        }
    }

    /// The selected session's attachments with their instances, or the
    /// new-session draft's runtimes.
    pub(in crate::ui) fn runtime_rows(&self) -> Vec<crate::ui::management::RuntimeRow> {
        if self.new_session_draft.is_some() {
            return crate::ui::management::draft_runtime_rows(
                self.draft_runtimes.as_deref().unwrap_or_default(),
                self.runtime_panel.listing.as_ref(),
            );
        }
        let attachments = self
            .selected
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .map(|state| state.runtime_attachments.attachments());
        match attachments {
            Some(attachments) => crate::ui::management::runtime_rows(
                attachments,
                self.runtime_panel.listing.as_ref(),
            ),
            None => Vec::new(),
        }
    }

    pub(super) fn submit_mcp_form(&mut self) {
        let Some(form) = self.mcp_panel.form.take() else {
            return;
        };
        let runtime_id = form.runtime.clone();
        // A runtime's server is in its table already.
        let persist = form.persist.target().filter(|_| runtime_id.is_none());
        let editing = form.editing;
        let original = form.original_name.clone();
        let (name, definition) = match form.definition() {
            Ok(value) => value,
            Err(error) => {
                self.show_error(error);
                self.mcp_panel.form = Some(form);
                return;
            }
        };
        let renamed = original.filter(|old| editing && *old != name);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = async {
                if let Some(old) = renamed {
                    client
                        .rename_mcp_server(cookie_agent_protocol::McpServerRenameParams {
                            runtime: runtime_id.clone(),
                            name: old,
                            new_name: name.clone(),
                        })
                        .await
                        .map_err(|error| error.to_string())?;
                }
                let mutation = if editing {
                    client
                        .edit_mcp_server(McpServerEditParams {
                            runtime: runtime_id.clone(),
                            name: name.clone(),
                            definition,
                        })
                        .await
                } else {
                    client
                        .add_mcp_server(McpServerAddParams {
                            runtime: runtime_id,
                            name: name.clone(),
                            definition,
                        })
                        .await
                }
                .map_err(|error| error.to_string())?;
                if let Some(target) = persist {
                    return client
                        .persist_mcp_server(McpServerPersistParams { name, target })
                        .await
                        .map(|result| result.server)
                        .map_err(|error| error.to_string());
                }
                Ok(mutation.server)
            }
            .await;
            let _ = updates.send(RpcUpdate::McpMutation {
                result: Box::new(result),
            });
        });
    }

    pub(super) fn dispatch_mcp_remove(&self, server: &McpServerInfo) {
        let params = McpServerNameParams {
            runtime: crate::ui::management::mutation_runtime(server),
            name: server.name.clone(),
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .remove_mcp_server(params)
                .await
                .map(|result| result.server)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::McpMutation {
                result: Box::new(result),
            });
        });
    }

    pub(super) fn dispatch_mcp_toggle(&self, server: &McpServerInfo, enabled: bool) {
        let params = McpServerSetEnabledParams {
            runtime: crate::ui::management::mutation_runtime(server),
            name: server.name.clone(),
            enabled,
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .set_mcp_server_enabled(params)
                .await
                .map(|result| result.server)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::McpMutation {
                result: Box::new(result),
            });
        });
    }

    /// Leaves `tool` of `server` out (`leave_out`) or takes it back, by
    /// editing the server's filters.
    pub(super) fn dispatch_mcp_tool_toggle(
        &mut self,
        server: &McpServerInfo,
        tool: &str,
        leave_out: bool,
    ) {
        let definition = match cookie_agent_client_state::mcp::toggle_tool(
            &server.definition,
            tool,
            leave_out,
        ) {
            Ok(definition) => definition,
            Err(refusal) => {
                self.status = refusal;
                return;
            }
        };
        let params = McpServerEditParams {
            runtime: crate::ui::management::mutation_runtime(server),
            name: server.name.clone(),
            definition,
        };
        self.status = format!(
            "{} {tool}…",
            if leave_out {
                "leaving out"
            } else {
                "taking back"
            }
        );
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .edit_mcp_server(params)
                .await
                .map(|result| result.server)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::McpMutation {
                result: Box::new(result),
            });
        });
    }

    pub(super) fn dispatch_mcp_reconnect(&self, params: McpServerReconnectParams) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .reconnect_mcp_server(params)
                .await
                .map(|result| result.server)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::McpMutation {
                result: Box::new(result),
            });
        });
    }

    /// Binds the loopback callback first, since its address goes into the
    /// authorization request, then forwards every redirect the browser sends
    /// to the daemon until one completes the flow.
    pub(super) fn dispatch_mcp_auth_begin(&mut self, server: String) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        let task = tokio::spawn(async move {
            let listener = match OAuthCallbackListener::bind().await {
                Ok(listener) => listener,
                Err(error) => {
                    let _ = updates.send(RpcUpdate::McpAuthBegan {
                        result: Err(format!("could not listen for the OAuth callback: {error}")),
                    });
                    return;
                }
            };
            let result = client
                .begin_mcp_auth(McpAuthBeginParams {
                    server: server.clone(),
                    redirect_uri: listener.redirect_uri(),
                })
                .await
                .map_err(|error| error.to_string());
            let began = result.is_ok();
            let _ = updates.send(RpcUpdate::McpAuthBegan { result });
            if !began {
                return;
            }
            while let Ok(callback) = listener.accept().await {
                let result = client
                    .complete_mcp_auth(McpAuthCompleteParams {
                        server: server.clone(),
                        callback_url: callback.url().to_owned(),
                    })
                    .await
                    .map(drop)
                    .map_err(|error| error.to_string());
                let _ = callback.respond(result.is_ok()).await;
                let completed = result.is_ok();
                let _ = updates.send(RpcUpdate::McpAuthCompleted {
                    server: server.clone(),
                    result,
                });
                if completed {
                    return;
                }
            }
        });
        self.mcp_panel.auth_listener = Some(AuthListener(task.abort_handle()));
    }

    /// The paste fallback for a browser on another machine, whose redirect
    /// to this machine's loopback never arrives.
    pub(super) fn dispatch_mcp_auth_complete(&self, server: String, callback_url: String) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .complete_mcp_auth(McpAuthCompleteParams {
                    server: server.clone(),
                    callback_url,
                })
                .await
                .map(drop)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::McpAuthCompleted { server, result });
        });
    }

    pub(super) fn dispatch_mcp_auth_cancel(&self, server: String) {
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .cancel_mcp_auth(McpAuthCancelParams {
                    server: server.clone(),
                })
                .await
                .map(|_| server)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::McpAuthCancelled { result });
        });
    }

    pub(super) async fn handle_permissions_key(&mut self, key: KeyEvent) {
        if self.permission_panel.form.is_some() {
            self.handle_permission_form_key(key);
            return;
        }
        self.permission_panel.notice = None;
        match key.code {
            KeyCode::Esc => self.modal = Modal::None,
            KeyCode::Up => self.permission_panel.move_selection(-1),
            KeyCode::Down => self.permission_panel.move_selection(1),
            KeyCode::PageUp => self.permission_panel.move_selection(-10),
            KeyCode::PageDown => self.permission_panel.move_selection(10),
            KeyCode::Home => self.permission_panel.selection.select(Some(0)),
            KeyCode::End => self.permission_panel.select_last(),
            KeyCode::Left | KeyCode::Right => {
                if let Some(row) = self.permission_panel.selected() {
                    let effect = step_effect(row.effect, key.code == KeyCode::Left);
                    self.set_permission_effect(&row, effect);
                }
            }
            KeyCode::Enter => {
                if self.permission_panel.add_row_selected() {
                    self.open_permission_form();
                } else if let Some(row) = self
                    .permission_panel
                    .selected()
                    .filter(|row| row.source.is_session_rule())
                {
                    self.permission_panel.form = Some(PermissionForm::edit(&row));
                }
            }
            KeyCode::Char('n') | KeyCode::Char('+') => self.open_permission_form(),
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => {
                self.remove_selected_permission();
            }
            KeyCode::Char('m') => self.open_mode_picker(),
            _ => {}
        }
    }

    fn handle_permission_form_key(&mut self, key: KeyEvent) {
        let Some(form) = &mut self.permission_panel.form else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.permission_panel.form = None;
                return;
            }
            KeyCode::Tab => form.cycle_focus(false),
            KeyCode::BackTab => form.cycle_focus(true),
            KeyCode::Up => form.cycle_focus(true),
            KeyCode::Down => form.cycle_focus(false),
            KeyCode::Enter => {
                self.submit_permission_form();
                return;
            }
            KeyCode::Left | KeyCode::Right => {
                let backward = key.code == KeyCode::Left;
                match form.focus {
                    PermissionFormFocus::Action => form.cycle_action(
                        &crate::ui::management::permission_actions(
                            self.permission_panel.result.as_ref(),
                        ),
                        backward,
                    ),
                    PermissionFormFocus::Effect => form.effect = step_effect(form.effect, backward),
                    PermissionFormFocus::Pattern => edit_plain_input(&mut form.pattern, key),
                }
            }
            _ if form.focus == PermissionFormFocus::Pattern => {
                edit_plain_input(&mut form.pattern, key);
            }
            _ => {}
        }
        form.error = None;
    }

    /// Open the new-rule form for the selected row's action.
    pub(super) fn open_permission_form(&mut self) {
        let action = self
            .permission_panel
            .selected()
            .map_or(PermissionAction::BASH, |row| row.action.clone());
        self.permission_panel.form = Some(PermissionForm::new(action));
    }

    /// Change a row's effect. An agent or default rule gains a session
    /// override with the same pattern; a session rule is updated.
    pub(super) fn set_permission_effect(&mut self, row: &PermissionRow, effect: PermissionEffect) {
        if row.effect == effect {
            return;
        }
        self.dispatch_permission_set(
            row.action.clone(),
            row.runtime.clone(),
            row.resource.clone(),
            effect,
        );
    }

    fn remove_selected_permission(&mut self) {
        let Some(row) = self.permission_panel.selected() else {
            return;
        };
        if row.source.is_session_rule() {
            self.dispatch_permission_clear(row.action, row.runtime, row.resource);
        } else {
            self.permission_panel.notice = Some(format!(
                "Only session rules can be removed; this one comes from the {}. \
                 Change its effect to override it for this session.",
                if row.source == PermissionRuleSource::Default {
                    "default"
                } else {
                    "agent"
                }
            ));
        }
    }

    pub(super) fn submit_permission_form(&mut self) {
        let Some(form) = &mut self.permission_panel.form else {
            return;
        };
        let pattern = form.pattern.as_str().trim();
        let resource = match cookie_agent_protocol::WildcardPattern::new(pattern) {
            Ok(resource) => resource.to_string(),
            Err(error) => {
                form.error = Some(if pattern.is_empty() {
                    "enter a pattern, or * for everything".into()
                } else {
                    format!("invalid pattern: {error}")
                });
                form.focus = PermissionFormFocus::Pattern;
                return;
            }
        };
        let form = self
            .permission_panel
            .form
            .take()
            .expect("permission form is open");
        match form.editing {
            Some((action, runtime, previous)) if action != form.action || previous != resource => {
                self.dispatch_permission_replace(
                    (action, runtime, previous),
                    form.action,
                    form.runtime,
                    resource,
                    form.effect,
                );
            }
            _ => self.dispatch_permission_set(form.action, form.runtime, resource, form.effect),
        }
    }

    /// Replace an edited session rule: set the new one, then clear the old
    /// one, in order on one task so the panel ends on the final overlay.
    fn dispatch_permission_replace(
        &mut self,
        (previous_action, previous_runtime, previous_resource): (
            PermissionAction,
            Option<cookie_agent_protocol::RuntimeId>,
            String,
        ),
        action: PermissionAction,
        runtime: Option<cookie_agent_protocol::RuntimeId>,
        resource: String,
        effect: PermissionEffect,
    ) {
        let (Ok(resource), Ok(previous_resource)) = (
            cookie_agent_protocol::WildcardPattern::new(resource),
            cookie_agent_protocol::WildcardPattern::new(previous_resource),
        ) else {
            return;
        };
        if self.permission_panel.draft {
            self.draft_permissions.remove(
                &previous_action,
                previous_runtime.as_ref(),
                &previous_resource,
            );
            self.draft_permissions.set(PermissionRule {
                runtime,
                action,
                resource,
                effect,
            });
            self.load_permission_preview();
            return;
        }
        let Some(session_id) = self.selected else {
            return;
        };
        let read = self.permission_reads.begin();
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = async {
                client
                    .set_session_permission(SessionPermissionSetParams {
                        runtime,
                        session: session_id,
                        action,
                        resource,
                        effect,
                    })
                    .await?;
                client
                    .clear_session_permission(SessionPermissionClearParams {
                        runtime: previous_runtime,
                        session: session_id,
                        action: previous_action,
                        resource: previous_resource,
                    })
                    .await
            }
            .await
            .map(|result| SessionPermissionGetResult {
                suggestions: Vec::new(),
                permissions: result.permissions,
                current_mode: None,
            })
            .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::PermissionsLoaded {
                session_id,
                read,
                result,
            });
        });
    }

    pub(super) fn dispatch_permission_set(
        &mut self,
        action: PermissionAction,
        runtime: Option<cookie_agent_protocol::RuntimeId>,
        resource: String,
        effect: PermissionEffect,
    ) {
        if self.permission_panel.draft {
            if let Ok(resource) = cookie_agent_protocol::WildcardPattern::new(resource) {
                self.draft_permissions.set(PermissionRule {
                    runtime,
                    action,
                    resource,
                    effect,
                });
                self.load_permission_preview();
            }
            return;
        }
        let Some(session_id) = self.selected else {
            return;
        };
        let Ok(resource) = cookie_agent_protocol::WildcardPattern::new(resource) else {
            return;
        };
        let read = self.permission_reads.begin();
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .set_session_permission(SessionPermissionSetParams {
                    runtime,
                    session: session_id,
                    action,
                    resource,
                    effect,
                })
                .await
                .map(|result| SessionPermissionGetResult {
                    suggestions: Vec::new(),
                    permissions: result.permissions,
                    current_mode: None,
                })
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::PermissionsLoaded {
                session_id,
                read,
                result,
            });
        });
    }

    pub(super) fn dispatch_permission_clear(
        &mut self,
        action: PermissionAction,
        runtime: Option<cookie_agent_protocol::RuntimeId>,
        resource: String,
    ) {
        if self.permission_panel.draft {
            if let Ok(resource) = cookie_agent_protocol::WildcardPattern::new(resource) {
                self.draft_permissions
                    .remove(&action, runtime.as_ref(), &resource);
                self.load_permission_preview();
            }
            return;
        }
        let Some(session_id) = self.selected else {
            return;
        };
        let Ok(resource) = cookie_agent_protocol::WildcardPattern::new(resource) else {
            return;
        };
        let read = self.permission_reads.begin();
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .clear_session_permission(SessionPermissionClearParams {
                    runtime,
                    session: session_id,
                    action,
                    resource,
                })
                .await
                .map(|result| SessionPermissionGetResult {
                    suggestions: Vec::new(),
                    permissions: result.permissions,
                    current_mode: None,
                })
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::PermissionsLoaded {
                session_id,
                read,
                result,
            });
        });
    }

    pub(in crate::ui) async fn handle_key(&mut self, key: KeyEvent) {
        self.dismiss_error_status_at(Instant::now());
        self.handle_key_inner(key).await;
        // A panel the onboarding panel handed over to may just have closed.
        self.resume_onboarding();
    }

    async fn handle_key_inner(&mut self, key: KeyEvent) {
        if key.code != KeyCode::Esc {
            self.last_escape = None;
        }
        if !(key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)) {
            self.last_quit_press = None;
        }
        // Ctrl+Z first takes back the composer's last destructive edit
        // (typing or pasting over a selection, a cut, a word delete). With
        // nothing to undo it suspends the TUI as it would any terminal
        // program; raw mode means the terminal does not do it for us. Job
        // control is Unix's only.
        if key.code == KeyCode::Char('z') && key.modifiers == KeyModifiers::CONTROL {
            if self.composer_focused() && self.input.can_undo() {
                self.mutate_input(|input| {
                    input.undo();
                });
            } else if cfg!(unix) {
                self.pending_suspend = true;
            }
            return;
        }
        if self.modal == Modal::None
            && self.current_approval().is_none()
            && self.current_question().is_none()
            && !self.command_palette_visible()
        {
            if !self.goal_bar_visible() {
                self.goal_focus = None;
                if key.code == KeyCode::F(6) && self.projected_goal().is_some() {
                    self.open_goal_detail();
                    return;
                }
            } else if key.code == KeyCode::F(6) {
                self.goal_focus = if self.goal_focus.is_some() {
                    None
                } else {
                    self.status = "Goal details".into();
                    Some(GoalBarAction::Details)
                };
                return;
            }
            if let Some(action) = self.goal_focus {
                match key.code {
                    KeyCode::Esc => {
                        self.goal_focus = None;
                        self.last_escape = None;
                        return;
                    }
                    KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                        self.cycle_goal_focus(
                            matches!(key.code, KeyCode::BackTab | KeyCode::Left)
                                || key.modifiers.contains(KeyModifiers::SHIFT),
                        );
                        return;
                    }
                    KeyCode::Enter => {
                        self.activate_goal_action(action);
                        return;
                    }
                    _ => {
                        self.goal_focus = None;
                    }
                }
            }
        }
        // Ctrl+F opens or closes the find bar; while it is open, it takes
        // the keys the composer would.
        if self.modal == Modal::None && !self.command_palette_visible() {
            if key.code == KeyCode::Char('f') && key.modifiers == KeyModifiers::CONTROL {
                self.toggle_find();
                return;
            }
            if self.handle_find_key(key) {
                return;
            }
        }
        match self.modal {
            Modal::GoalDetail => self.handle_goal_detail_key(key),
            Modal::Background => self.handle_background_key(key),
            Modal::Queue => self.handle_queue_panel_key(key),
            Modal::Plugins => self.handle_plugin_key(key),
            Modal::AgentDocuments => self.handle_agent_documents_key(key),
            Modal::Config => self.handle_config_key(key),
            Modal::Onboarding => self.handle_onboarding_key(key),
            Modal::Memory => self.handle_memory_key(key),
            Modal::Cron => self.handle_cron_key(key).await,
            Modal::Webhooks => self.handle_webhook_key(key).await,
            Modal::Forwards => self.handle_forward_key(key),
            Modal::Files => self.handle_files_key(key),
            Modal::Projects => self.handle_project_picker(key).await,
            Modal::Sessions => self.handle_session_picker(key).await,
            Modal::Presets | Modal::AgentOptions => self.handle_selection_picker(key).await,
            Modal::Agents => self.handle_agent_picker_key(key).await,
            Modal::Models | Modal::ConnectProviders
                if key.code == KeyCode::F(5) && key.modifiers.is_empty() =>
            {
                self.request_catalog_refresh();
            }
            Modal::Models => self.handle_model_picker_key(key).await,
            Modal::Variants => self.handle_variant_picker_key(key).await,
            Modal::ConnectProviders => self.handle_connect_provider_key(key),
            Modal::ConnectDetails => self.handle_connect_details_key(key),
            Modal::ConnectSetup => self.handle_connect_setup_key(key),
            Modal::ConnectError => self.handle_connect_error_key(key),
            Modal::DisconnectConfirm => self.handle_disconnect_confirm_key(key),
            Modal::UserMessage => self.handle_user_menu_key(key).await,
            Modal::RevertConfirm | Modal::ForkConfirm => self.handle_revert_confirm_key(key).await,
            Modal::RestartConfirm => self.handle_restart_confirm_key(key),
            Modal::AttachConfirm => self.handle_attach_offer_key(key).await,
            Modal::Mcp => self.handle_mcp_key(key).await,
            Modal::Runtimes => self.handle_runtime_key(key),
            Modal::Permissions => self.handle_permissions_key(key).await,
            Modal::Keys => self.handle_keys_panel_key(key),
            Modal::PermissionModes => self.handle_mode_picker_key(key),
            Modal::Usage => match key.code {
                KeyCode::Esc => self.modal = Modal::None,
                KeyCode::Up => self.usage_panel.scroll_up(1),
                KeyCode::Down => self.usage_panel.scroll_down(1),
                KeyCode::PageUp => self.usage_panel.page_up(),
                KeyCode::PageDown => self.usage_panel.page_down(),
                _ => {}
            },
            Modal::About => match key.code {
                KeyCode::Esc => self.modal = Modal::None,
                KeyCode::Up => self.about_panel.scroll_up(1),
                KeyCode::Down => self.about_panel.scroll_down(1),
                KeyCode::PageUp => self.about_panel.page_up(),
                KeyCode::PageDown => self.about_panel.page_down(),
                KeyCode::Home => self.about_panel.scroll = 0,
                KeyCode::End => self.about_panel.scroll_down(u16::MAX),
                _ => {}
            },
            Modal::None
                if self.current_approval().is_none()
                    && self.current_question().is_none()
                    && !self.command_palette_visible()
                    && agent_cycle_backward(key).is_some() =>
            {
                self.cycle_agent(agent_cycle_backward(key).expect("agent cycle key"));
            }
            Modal::None
                if !self.command_palette_visible()
                    && key.code == KeyCode::Char('o')
                    && key.modifiers == KeyModifiers::CONTROL =>
            {
                // Ctrl-O switches between the reduced and the full
                // transcript, and saves the choice.
                self.set_transcript_mode(self.tui_config.transcript.toggled());
            }
            Modal::None
                if self.current_approval().is_none()
                    && self.current_question().is_none()
                    && !self.command_palette_visible()
                    && key.code == KeyCode::Char('t')
                    && key.modifiers == KeyModifiers::CONTROL =>
            {
                // Ctrl-T cycles the draft model's variants, like clicking the
                // bracketed variant suffix in the composer title.
                if self.draft_is_acp() || self.draft_variants().len() > 1 {
                    self.cycle_draft_variant();
                } else {
                    self.status = "this model has no other variants".into();
                }
            }
            Modal::None
                if !self.command_palette_visible()
                    && key.code == KeyCode::Char('b')
                    && key.modifiers == KeyModifiers::CONTROL =>
            {
                self.toggle_sidebar();
            }
            Modal::None
                if !self.command_palette_visible()
                    && self.ux.sidebar_shown
                    && key.modifiers == KeyModifiers::ALT
                    && matches!(key.code, KeyCode::Up | KeyCode::Down) =>
            {
                self.switch_sidebar_session(key.code == KeyCode::Down);
            }
            Modal::None if self.command_palette_visible() => self.handle_palette_key(key).await,
            Modal::None if self.current_approval().is_some() => self.handle_approval_key(key).await,
            Modal::None if self.current_question().is_some() => self.handle_question_key(key).await,
            Modal::None if key.code == KeyCode::Esc && self.selection.is_some() => {
                // Esc retires a selection before it ever counts toward the
                // double-Esc run cancel.
                self.selection = None;
                self.last_escape = None;
            }
            // Esc in an empty composer takes back a message the daemon is
            // slow to answer.
            Modal::None if key.code == KeyCode::Esc && self.take_back_target().is_some() => {
                self.last_escape = None;
                if let Some(outgoing) = self.take_back_target() {
                    self.edit_outgoing(&outgoing);
                }
            }
            // `/new` goes straight to the composer; Esc there leaves the
            // new session for the one behind it, keeping its draft.
            Modal::None if key.code == KeyCode::Esc && self.new_session_draft.is_some() => {
                self.last_escape = None;
                self.new_session_draft = None;
                self.follow_composer_slot();
                self.status = "back from the new session; /new returns to its draft".into();
            }
            Modal::None if key.code == KeyCode::Esc => {
                if self.register_escape(Instant::now()) {
                    if self.status == ESC_AGAIN_TO_STOP {
                        self.status.clear();
                    }
                    self.cancel_active_run();
                } else if self.run_stoppable() {
                    self.status = ESC_AGAIN_TO_STOP.into();
                }
            }
            Modal::None
                if key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                // With an active selection ctrl+c is copy; without one it
                // cancels the active run, and with nothing to interrupt a
                // second press inside the quit window exits.
                if let Some(text) = self.selected_text() {
                    self.selection = None;
                    self.last_quit_press = None;
                    if text.is_empty() {
                        self.status = "nothing to copy in the selection".into();
                    } else {
                        self.copy_to_clipboard(text);
                    }
                } else if self.selected_active_run().is_some() || self.selected_compacting() {
                    self.last_quit_press = None;
                    self.cancel_active_run();
                } else if self.register_quit_press(Instant::now()) {
                    self.should_quit = true;
                } else {
                    self.status = "press ctrl+c again to quit".into();
                }
            }
            Modal::None
                if key.code == KeyCode::Char('x')
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(self.selection, Some(TextSelection::Composer { .. })) =>
            {
                // Composer-only cut: copy the selected draft text, then
                // remove it from the buffer.
                if let Some(text) = self.selected_text()
                    && !text.is_empty()
                {
                    let (start, end) = self
                        .selection
                        .map(|selection| selection.byte_range())
                        .unwrap_or((0, 0));
                    self.selection = None;
                    self.copy_to_clipboard(text);
                    self.input.checkpoint();
                    self.input.delete_byte_range(start, end);
                }
            }
            // `r` and `e` in an empty composer act on a message not sent.
            Modal::None if self.unsent_key_target(&key).is_some() => {
                if let Some((outgoing, action)) = self.unsent_key_target(&key) {
                    self.act_on_outgoing_key(&outgoing, action);
                }
            }
            Modal::None => self.handle_input_key(key).await,
        }
    }

    /// Handle one mouse event. Returns whether a redraw is needed: every
    /// button/wheel event redraws, while pointer motion redraws only when it
    /// actually changed the hovered element.
    pub(in crate::ui) async fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.handle_press(mouse.column, mouse.row).await;
                true
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.handle_pointer_drag(mouse.column, mouse.row);
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.handle_release().await;
                true
            }
            MouseEventKind::ScrollUp => {
                self.handle_wheel(mouse.column, mouse.row, true);
                true
            }
            MouseEventKind::ScrollDown => {
                self.handle_wheel(mouse.column, mouse.row, false);
                true
            }
            MouseEventKind::Moved => {
                self.pointer = Some((mouse.column, mouse.row));
                self.update_hover(mouse.column, mouse.row)
            }
            _ => false,
        }
    }

    /// Left-button press: a plain click anywhere clears a finished
    /// selection. Presses inside the conversation viewport or the composer
    /// text rect (with no overlay owning the pointer) are held as pending
    /// presses until motion decides click-or-drag; every other press is an
    /// immediate click, preserving scrollbar capture and panel behavior.
    pub(super) async fn handle_press(&mut self, column: u16, row: u16) {
        self.dismiss_error_status_at(Instant::now());
        self.selection = None;
        self.pending_press = None;
        self.drag_autoscroll = None;
        // Overlay ownership comes from state, not hit geometry: a modal or
        // approval that opened since the last frame still owns its presses.
        let overlay = self.command_palette_visible()
            || self.modal != Modal::None
            || self.current_approval().is_some()
            || self.current_question().is_some();
        if !overlay {
            if self
                .hit_map
                .conversation
                .is_some_and(|viewport| contains(viewport, column, row))
            {
                self.pending_press = Some(PendingPress {
                    column,
                    row,
                    target: PressTarget::Conversation,
                    clicked: self.pointer_target_at(column, row),
                });
                return;
            }
            if let Some(hit) = self
                .hit_map
                .input
                .filter(|hit| contains(hit.rect, column, row))
            {
                // The composer's scrollbar column keeps its immediate
                // behavior (page/thumb capture); only text cells can start
                // a selection.
                let on_scrollbar = hit
                    .scrollbar
                    .is_some_and(|geometry| contains(geometry.track, column, row));
                if !on_scrollbar && contains(hit.text_rect, column, row) {
                    self.pending_press = Some(PendingPress {
                        column,
                        row,
                        target: PressTarget::Composer,
                        clicked: self.pointer_target_at(column, row),
                    });
                    return;
                }
            }
        }
        self.handle_click(column, row).await;
    }

    /// Pointer motion with the button held: scrollbar drags stay scrollbar
    /// drags; a pending press moved past the threshold becomes a selection
    /// whose head follows the pointer.
    pub(super) fn handle_pointer_drag(&mut self, column: u16, row: u16) {
        if self.scrollbar_drag.is_some() {
            self.handle_drag(column, row);
            return;
        }
        let Some(press) = self.pending_press else {
            return;
        };
        match press.target {
            PressTarget::Conversation => {
                let Some(viewport) = self.hit_map.conversation else {
                    self.pending_press = None;
                    return;
                };
                let point = self.conversation_point(viewport, column, row);
                if let Some(TextSelection::Conversation { head, .. }) = &mut self.selection {
                    *head = point;
                } else if column.abs_diff(press.column) > DRAG_THRESHOLD_CELLS
                    || row.abs_diff(press.row) > DRAG_THRESHOLD_CELLS
                {
                    let anchor = self.conversation_point(viewport, press.column, press.row);
                    self.selection = Some(TextSelection::Conversation {
                        anchor,
                        head: point,
                    });
                }
                // Past the pane's top or bottom edge, frame ticks scroll the
                // selection on until the pointer comes back or lets go.
                self.drag_autoscroll = (self.selection.is_some()
                    && (row < viewport.y || row >= viewport.bottom()))
                .then_some((column, row));
            }
            PressTarget::Composer => {
                let Some(hit) = self.hit_map.input else {
                    self.pending_press = None;
                    return;
                };
                let point = self.composer_point(hit, column, row);
                if let Some(TextSelection::Composer { head, .. }) = &mut self.selection {
                    *head = point;
                    return;
                }
                if column.abs_diff(press.column) > DRAG_THRESHOLD_CELLS
                    || row.abs_diff(press.row) > DRAG_THRESHOLD_CELLS
                {
                    let anchor = self.composer_point(hit, press.column, press.row);
                    self.selection = Some(TextSelection::Composer {
                        anchor,
                        head: point,
                    });
                }
            }
        }
    }

    /// Button release: a finished drag keeps its selection; a pending press
    /// that never became a drag dispatches its click on what was under the
    /// press.
    pub(super) async fn handle_release(&mut self) {
        self.scrollbar_drag = None;
        self.drag_autoscroll = None;
        if self.selection.is_some() {
            self.pending_press = None;
            return;
        }
        let Some(press) = self.pending_press.take() else {
            return;
        };
        self.handle_click_on(press.clicked, press.column, press.row)
            .await;
    }

    /// A conversation cell in content coordinates: `(logical line, display
    /// column)` inside the rendered lines, so the selection survives
    /// scrolling while it is held. A row above or below the pane reads as
    /// its first or last row.
    pub(super) fn conversation_point(&self, viewport: Rect, column: u16, row: u16) -> (usize, u16) {
        let row = row
            .saturating_sub(viewport.y)
            .min(viewport.height.saturating_sub(1));
        let line = self
            .conversation_scroll
            .offset
            .saturating_add(usize::from(row));
        let column = column.saturating_sub(viewport.x).min(viewport.width);
        (line, column)
    }

    /// One frame of drag autoscroll: with a conversation selection held
    /// above or below the pane, scroll toward the pointer, faster the
    /// further out it is, and move the selection head to the row now under
    /// it. Whether anything moved.
    pub(in crate::ui) fn drag_autoscroll_tick(&mut self) -> bool {
        let (Some((column, row)), Some(viewport)) =
            (self.drag_autoscroll, self.hit_map.conversation)
        else {
            return false;
        };
        if self.pending_press.is_none()
            || !matches!(self.selection, Some(TextSelection::Conversation { .. }))
        {
            self.drag_autoscroll = None;
            return false;
        }
        let before = self.conversation_scroll.offset;
        if row < viewport.y {
            self.conversation_scroll
                .up(usize::from(viewport.y - row).min(DRAG_AUTOSCROLL_MAX_ROWS));
        } else if row >= viewport.bottom() {
            let rows = usize::from(row - viewport.bottom()) + 1;
            // Past the end there is nothing to reveal: the render clamps the
            // offset, and following stays put.
            if !self.conversation_scroll.following {
                self.conversation_scroll
                    .down(rows.min(DRAG_AUTOSCROLL_MAX_ROWS));
            }
        } else {
            self.drag_autoscroll = None;
            return false;
        }
        let point = self.conversation_point(viewport, column, row);
        if let Some(TextSelection::Conversation { head, .. }) = &mut self.selection {
            *head = point;
        }
        self.conversation_scroll.offset != before
    }

    /// A composer cell as the nearest draft byte offset.
    pub(super) fn composer_point(&self, hit: InputHit, column: u16, row: u16) -> usize {
        self.input.byte_at_display_position(
            row.saturating_sub(hit.text_rect.y)
                .min(hit.text_rect.height.saturating_sub(1)),
            column
                .saturating_sub(hit.text_rect.x)
                .min(hit.text_rect.width),
        )
    }

    /// Patch the mouse text selection over the already-rendered cells,
    /// exactly like hover: a pure style pass that can never change layout.
    /// The selection background leaves cell foregrounds (code highlighting)
    /// intact, and keyboard selection keeps its own distinct style.
    pub(super) fn apply_selection(&self, frame: &mut ratatui::Frame) {
        let Some(selection) = self.selection else {
            return;
        };
        let style = self.theme.text_selection();
        match selection {
            TextSelection::Conversation { .. } => {
                let (start, end) = selection.ordered();
                let Some(viewport) = self.hit_map.conversation else {
                    return;
                };
                let offset = self.conversation_scroll.offset;
                for line in start.0..=end.0 {
                    let Some(row_in_view) = line.checked_sub(offset) else {
                        continue;
                    };
                    if row_in_view >= usize::from(viewport.height) {
                        break;
                    }
                    let y = viewport.y.saturating_add(row_in_view as u16);
                    let column_start = if line == start.0 { start.1 } else { 0 };
                    let column_end = if line == end.0 { end.1 } else { viewport.width };
                    let column_start = column_start.min(viewport.width);
                    let column_end = column_end.min(viewport.width);
                    for x in column_start..column_end {
                        let cell = &mut frame.buffer_mut()[(viewport.x.saturating_add(x), y)];
                        cell.set_style(style);
                    }
                }
            }
            TextSelection::Composer { .. } => {
                let (start, end) = selection.byte_range();
                let Some(hit) = self.hit_map.input else {
                    return;
                };
                for (row, column_start, column_end) in self.input.selection_cells(start, end) {
                    if row >= hit.text_rect.height {
                        continue;
                    }
                    let y = hit.text_rect.y.saturating_add(row);
                    let column_end = column_end.min(hit.text_rect.width);
                    for x in column_start..column_end {
                        let cell = &mut frame.buffer_mut()[(hit.text_rect.x.saturating_add(x), y)];
                        cell.set_style(style);
                    }
                }
            }
        }
    }

    /// The animation bucket (0–3) for the streaming "thinking…" ellipsis:
    /// one step per twelve 33ms frames ≈ 400ms.
    pub(in crate::ui) fn clock_bucket(&self) -> u8 {
        u8::try_from(self.animation_ticks % 4).unwrap_or(0)
    }

    /// Animate live runs, streaming parts, tools, and waiting producers.
    /// Every check is a field or a count the reducer keeps: the event loop
    /// asks at every pass.
    pub(in crate::ui) fn animation_active(&self) -> bool {
        self.selected
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .is_some_and(|state| {
                state.active_run.is_some()
                    || state.is_compacting()
                    || crate::state::SessionState::has_open_thinking(state)
                    || crate::state::SessionState::has_running_tool(state)
                    || state.has_pending_producers()
            })
            // The disconnect banner counts the seconds the connection is down.
            || self.reconnecting
            // A session whose replay is under way spins until it shows; one
            // that never arrives does not keep the clock going.
            || (self.store.has_replays()
                && self.selected.is_some_and(|session_id| {
                    !self.store.sessions.contains_key(&session_id)
                        && self.store.session_loading(session_id).is_some()
                }))
    }

    /// How long the selected session's ended background command settles
    /// yet, whose row then draws again; `None` when none does.
    pub(super) fn background_settles_in(&self) -> Option<std::time::Duration> {
        let state = self.selected.and_then(|id| self.store.sessions.get(&id))?;
        let now = self.transcript_now();
        let at = state.background_settles_at(now)?;
        Some(std::time::Duration::try_from(at.duration_since(now)).unwrap_or_default())
    }

    pub(super) fn working_state(&self) -> Option<WorkingState> {
        let state = self.selected.and_then(|id| self.store.sessions.get(&id))?;
        if state.is_compacting() {
            return Some(WorkingState::Compacting);
        }
        if state.active_run.is_some() {
            // Who the run waits on, when it waits: the user first.
            if state
                .approvals
                .iter()
                .any(cookie_agent_client_state::ApprovalState::is_visible_user_escalation)
            {
                return Some(WorkingState::WaitingForUser);
            }
            let reviewing = state
                .approvals
                .iter()
                .filter(|approval| approval.is_under_review());
            let calls = reviewing.clone().count();
            if calls > 0 {
                return Some(WorkingState::Reviewing {
                    calls,
                    since: reviewing.filter_map(|approval| approval.requested_at).min(),
                });
            }
            return Some(WorkingState::Working);
        }
        let count = state.pending_inputs.len() + state.waiting_producers();
        (count > 0).then_some(WorkingState::Queued(count))
    }

    /// Advance the animation one [`ANIMATION_STEP`]: the spinner's next
    /// glyph and the "thinking…" ellipsis's next dot. Returns whether the
    /// [`Self::clock_bucket`] changed, the only input to the drawn view
    /// that moves with the animation.
    pub(in crate::ui) fn animation_tick(&mut self) -> bool {
        let before = self.clock_bucket();
        self.animation_ticks = self.animation_ticks.wrapping_add(1);
        self.clock_bucket() != before
    }

    /// A captured scrollbar thumb drag keeps its grab anchor and resolves
    /// against the original geometry even when the pointer leaves the track.
    pub(super) fn handle_drag(&mut self, column: u16, row: u16) {
        let Some(drag) = self.scrollbar_drag else {
            return;
        };
        let _ = column;
        match drag.target {
            ScrollbarTarget::Conversation => {
                let Some(geometry) = self.scrollbar_geometry else {
                    self.scrollbar_drag = None;
                    return;
                };
                let offset = geometry.offset_for_thumb_anchor(row, drag.grab_row);
                self.conversation_scroll
                    .scroll_to(geometry.clamp_offset(offset));
            }
            ScrollbarTarget::Input => {
                let Some(geometry) = self.hit_map.input.and_then(|hit| hit.scrollbar) else {
                    self.scrollbar_drag = None;
                    return;
                };
                let offset = geometry.offset_for_thumb_anchor(row, drag.grab_row);
                self.input.scroll_to(geometry.clamp_offset(offset));
            }
        }
    }

    pub(in crate::ui) fn handle_wheel(&mut self, column: u16, row: u16, up: bool) {
        // Wheel ownership comes from current state, never stale geometry:
        // during an overlay transition the hit map can describe a panel
        // that is already gone (or miss one that just opened), so a rect
        // only targets the scroll *within* a surface state says is open.
        // Ownership order matches the render stacking and click/hover
        // routing exactly — palette, modal, approval, content — so a wheel
        // over overlapping panels reaches the topmost one, never the panel
        // it obscures.
        if self.command_palette_visible()
            && self
                .hit_map
                .palette
                .is_some_and(|rect| contains(rect, column, row))
        {
            self.move_palette_selection(up);
            return;
        }
        if self.modal != Modal::None {
            if self.modal == Modal::Files {
                self.scroll_files(column, row, up);
                return;
            }
            if self.modal == Modal::Onboarding {
                self.scroll_onboarding(if up { -3 } else { 3 });
                return;
            }
            if self.modal == Modal::GoalDetail {
                self.scroll_goal_detail(up);
                return;
            }
            if self.modal == Modal::ConnectDetails {
                self.scroll_connect_details(up);
                return;
            }
            if self.modal == Modal::Permissions {
                if self.permission_panel.form.is_none() {
                    self.permission_panel
                        .move_selection(if up { -1 } else { 1 });
                }
                return;
            }
            if self.modal == Modal::Usage {
                if up {
                    self.usage_panel.scroll_up(3);
                } else {
                    self.usage_panel.scroll_down(3);
                }
                return;
            }
            if self.modal == Modal::About {
                if up {
                    self.about_panel.scroll_up(3);
                } else {
                    self.about_panel.scroll_down(3);
                }
                return;
            }
            if self
                .hit_map
                .picker
                .is_some_and(|rect| contains(rect, column, row))
            {
                let len = match self.modal {
                    Modal::Sessions => {
                        self.session_search.focus_list();
                        self.session_search_ids().len()
                    }
                    Modal::Models => {
                        self.model_search.focus_list();
                        self.picker_entry_count()
                    }
                    Modal::Agents => {
                        self.agent_search.focus_list();
                        self.picker_entry_count()
                    }
                    Modal::Presets | Modal::Variants | Modal::Projects | Modal::AgentOptions => {
                        self.picker_entry_count()
                    }
                    Modal::ConnectProviders => self.filtered_providers().len(),
                    Modal::UserMessage => self.user_menu_actions().len(),
                    Modal::ConnectDetails
                    | Modal::ConnectSetup
                    | Modal::ConnectError
                    | Modal::DisconnectConfirm
                    | Modal::RevertConfirm
                    | Modal::ForkConfirm
                    | Modal::RestartConfirm
                    | Modal::AttachConfirm
                    | Modal::Mcp
                    | Modal::Runtimes
                    | Modal::Permissions
                    | Modal::Usage
                    | Modal::About
                    | Modal::GoalDetail
                    | Modal::Background
                    | Modal::Queue
                    | Modal::Onboarding
                    | Modal::Keys
                    | Modal::PermissionModes
                    | Modal::Plugins
                    | Modal::AgentDocuments
                    | Modal::Config
                    | Modal::Memory
                    | Modal::Cron
                    | Modal::Webhooks
                    | Modal::Forwards
                    | Modal::Files
                    | Modal::None => 0,
                };
                move_picker_selection(&mut self.picker_state, len, up);
            }
            return;
        }
        // A visible approval panel swallows the wheel wherever it lands,
        // owned by state so the panel claims the gesture even before its
        // geometry renders; its rect only targets the panel scroll.
        if self.current_approval().is_some() {
            if self
                .hit_map
                .approval
                .is_some_and(|rect| contains(rect, column, row))
            {
                self.scroll_approval(up, 3);
            }
            return;
        }
        // Over the question panel the wheel scrolls it; the conversation
        // above it still scrolls, the composer under it does not.
        if self.current_question().is_some() {
            if self
                .hit_map
                .question
                .is_some_and(|rect| contains(rect, column, row))
            {
                self.scroll_question(up, 3);
                return;
            }
            if self
                .hit_map
                .input
                .is_some_and(|hit| contains(hit.rect, column, row))
            {
                return;
            }
        }
        if self
            .hit_map
            .input
            .is_some_and(|hit| contains(hit.rect, column, row))
        {
            // The composer wheel-scrolls only when its content overflows
            // the (ceiling-height) box; a fitting draft has nothing to
            // scroll, and the gesture must not leak through to the
            // conversation beneath.
            if self.input.has_overflow() {
                self.input.move_wheel(up);
            }
            return;
        }
        // The reserved scrollbar column scrolls by the same step as the
        // content beside it, both ways.
        if self
            .hit_map
            .ux
            .archived_result
            .is_some_and(|rect| contains(rect, column, row))
        {
            self.scroll_archived_page(if up { -3 } else { 3 });
            return;
        }
        if [self.hit_map.scrollbar, self.hit_map.conversation]
            .into_iter()
            .flatten()
            .any(|rect| contains(rect, column, row))
        {
            if up {
                self.conversation_scroll.up(3);
            } else {
                self.conversation_scroll.down(3);
            }
            return;
        }
        if self
            .hit_map
            .tree
            .is_some_and(|rect| contains(rect, column, row))
        {
            if up {
                self.move_tree_selection(true);
            } else {
                self.move_tree_selection(false);
            }
        }
    }
}
