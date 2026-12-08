//! Composer input, submission, steering queue, and session commands.

use super::*;

impl App {
    /// Retire any composer-leg selection: its byte offsets address the
    /// draft as it was when the drag happened, so a later buffer mutation
    /// or cursor move would leave it painting and cutting the wrong slice.
    /// Conversation selections address rendered lines and are unaffected.
    pub(super) fn retire_composer_selection(&mut self) {
        if matches!(self.selection, Some(TextSelection::Composer { .. })) {
            self.selection = None;
        }
    }

    /// Mutate the composer draft, retiring any composer-leg selection.
    pub(super) fn mutate_input(&mut self, mutation: impl FnOnce(&mut InputState)) {
        mutation(&mut self.input);
        self.retire_composer_selection();
    }

    /// Move the composer cursor, retiring any composer-leg selection the
    /// same way a mutation does.
    pub(super) fn navigate_input(&mut self, navigation: impl FnOnce(&mut InputState)) {
        navigation(&mut self.input);
        self.retire_composer_selection();
    }

    /// Delete a non-empty composer selection, as Backspace and Delete do in
    /// any editor. Returns whether there was one to delete.
    fn delete_composer_selection(&mut self) -> bool {
        let Some(selection @ TextSelection::Composer { .. }) = self.selection else {
            return false;
        };
        let (start, end) = selection.byte_range();
        if start == end {
            return false;
        }
        self.mutate_input(|input| input.delete_byte_range(start, end));
        true
    }

    /// The composer holds keyboard focus whenever nothing sits on top of it:
    /// no modal, palette, or approval panel, and no goal-bar focus (F6). A
    /// read-only snapshot never takes input, so it is never focused. Clicks
    /// elsewhere in the conversation do not move focus.
    pub(in crate::ui) fn composer_focused(&self) -> bool {
        self.modal == Modal::None
            && self.palette.is_none()
            && self.current_approval().is_none()
            && self.current_question().is_none()
            && self.goal_focus.is_none()
            && self.session_writable()
    }

    /// Whether the composer may send to the current view: a read-only
    /// snapshot accepts a message only as the first one of a pending new
    /// root session.
    pub(super) fn session_writable(&self) -> bool {
        self.new_session_draft.is_some()
            || self
                .selected
                .is_none_or(|session| !self.read_only_sessions.contains(&session))
    }

    pub(in crate::ui) async fn handle_input_key(&mut self, key: KeyEvent) {
        // The palette opens from anywhere, read-only views included, and
        // leaves the draft untouched. `/` opens it only on an empty draft so
        // paths and other mid-text slashes still type.
        if (key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL)
            || (key.code == KeyCode::Char('/')
                && is_printable_key(key)
                && self.input.as_str().is_empty())
        {
            self.open_command_palette();
            return;
        }
        if !self.session_writable() {
            self.status = "Session is owned by another cookie process; input is disabled.".into();
            return;
        }
        if self.runtime.phase() == RuntimePhase::ErrorRetry
            && key.code == KeyCode::Enter
            && self.input.as_str().is_empty()
        {
            self.status = "Retrying runtime snapshot…".into();
            self.refresh_coherent_lists().await;
            return;
        }
        if self.runtime.phase() == RuntimePhase::Loading {
            self.status = "loading runtime snapshot".into();
            return;
        }
        if is_newline_key(key) {
            self.mutate_input(|input| input.insert_newline());
            return;
        }
        // A selection is deleted whole, with or without Ctrl, rather than
        // retired in favor of a one-character or one-word delete.
        if matches!(key.code, KeyCode::Backspace | KeyCode::Delete)
            && self.delete_composer_selection()
        {
            return;
        }
        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                self.submit_input(InputDelivery::Queue).await;
            }
            KeyCode::Enter => self.submit_input(InputDelivery::Steer).await,
            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.mutate_input(|input| input.delete_word_left());
            }
            // At the start of the draft, Backspace takes back the newest
            // attachment, the chip just before the text.
            KeyCode::Backspace
                if self.input.cursor_byte() == 0
                    && (!self.attachments.is_empty() || self.draft_uploads() > 0) =>
            {
                self.remove_last_attachment();
            }
            KeyCode::Backspace => {
                self.mutate_input(|input| input.backspace());
            }
            KeyCode::Delete if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.mutate_input(|input| input.delete_word_right());
            }
            KeyCode::Delete => {
                self.mutate_input(|input| input.delete());
            }
            KeyCode::Left if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.navigate_input(|input| input.move_word_left());
            }
            KeyCode::Left => self.navigate_input(|input| input.move_left()),
            KeyCode::Right if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.navigate_input(|input| input.move_word_right());
            }
            KeyCode::Right => self.navigate_input(|input| input.move_right()),
            KeyCode::Up => {
                // Recall gesture: with an empty composer and a non-empty
                // pending lane, Up withdraws the newest pending message back
                // for editing instead of moving a cursor that has nothing
                // to move through.
                if self.input.as_str().is_empty() && self.newest_own_input_seq().is_some() {
                    self.recall_newest_pending();
                } else {
                    self.navigate_input(|input| input.move_up());
                }
            }
            KeyCode::Down => self.navigate_input(|input| input.move_down()),
            KeyCode::PageUp => {
                let page = self
                    .hit_map
                    .conversation
                    .map_or(1, |rect| rect.height.max(1));
                self.conversation_scroll.up(usize::from(page));
            }
            KeyCode::PageDown => {
                let page = self
                    .hit_map
                    .conversation
                    .map_or(1, |rect| rect.height.max(1));
                self.conversation_scroll.down(usize::from(page));
            }
            KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.navigate_input(|input| input.move_buffer_home());
            }
            KeyCode::Home => self.navigate_input(|input| input.move_home()),
            KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.navigate_input(|input| input.move_buffer_end());
            }
            KeyCode::End => self.navigate_input(|input| input.move_end()),
            // Select the whole draft, cursor at its end, ready for Ctrl-C,
            // Ctrl-X, Backspace, a paste, or typing over it.
            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                let len = self.input.as_str().len();
                self.navigate_input(|input| input.move_buffer_end());
                if len > 0 {
                    self.selection = Some(TextSelection::Composer {
                        anchor: 0,
                        head: len,
                    });
                }
            }
            KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                self.navigate_input(|input| input.move_end());
            }
            KeyCode::Char(character) if is_printable_key(key) => {
                // Typing over a selection replaces it, as a paste does.
                self.delete_composer_selection();
                self.mutate_input(|input| input.insert(character));
            }
            _ => {}
        }
    }

    pub(in crate::ui) fn handle_paste(&mut self, text: &str) {
        if self.command_palette_visible() {
            self.paste_into_palette(text);
            return;
        }
        if self.modal == Modal::Sessions && self.paste_into_session_rename(text) {
            return;
        }
        if self.modal == Modal::Projects {
            self.paste_into_project_create(text);
            return;
        }
        if self.modal == Modal::Sessions {
            let sanitized = text.replace(['\r', '\n'], "");
            self.session_search.focus_input();
            self.session_search.input_mut().insert_text(&sanitized);
            self.session_search_changed();
            return;
        }
        if self.modal == Modal::ConnectDetails && self.provider_sign_in.is_some() {
            self.dispatch_provider_auth_complete(text.trim().to_owned());
            self.status = "Finishing the sign-in…".into();
            return;
        }
        if self.modal == Modal::ConnectProviders {
            let sanitized = text.replace(['\r', '\n'], "");
            self.provider_search.focus_input();
            self.provider_search.input_mut().insert_text(&sanitized);
            self.provider_search_changed();
            return;
        }
        if self.modal == Modal::Models {
            let sanitized = text.replace(['\r', '\n'], "");
            self.model_search.focus_input();
            self.model_search.input_mut().insert_text(&sanitized);
            self.model_search_changed();
            return;
        }
        if self.modal == Modal::Agents {
            let sanitized = text.replace(['\r', '\n'], "");
            self.agent_search.focus_input();
            self.agent_search.input_mut().insert_text(&sanitized);
            self.agent_search_changed();
            return;
        }
        if self.modal == Modal::ConnectSetup {
            let mut sanitized = Zeroizing::new(text.replace(['\r', '\n'], ""));
            if let Some(form) = &mut self.provider_form {
                match form.focus() {
                    ProviderFormFocus::Credential(index) => {
                        form.error = None;
                        form.secrets[index]
                            .input
                            .insert_owned(std::mem::take(&mut *sanitized));
                    }
                    ProviderFormFocus::Setup(index) => {
                        form.error = None;
                        form.setup[index]
                            .input
                            .insert_owned(std::mem::take(&mut *sanitized));
                    }
                    ProviderFormFocus::AuthMethod
                    | ProviderFormFocus::Submit
                    | ProviderFormFocus::Cancel => {}
                }
            }
            return;
        }
        if self.modal == Modal::Mcp {
            if self.mcp_panel.form.is_none()
                && let Some(auth) = &self.mcp_panel.auth
            {
                self.dispatch_mcp_auth_complete(auth.server.clone(), text.trim().to_owned());
                return;
            }
            if let Some(input) = self
                .mcp_panel
                .form
                .as_mut()
                .and_then(McpForm::focused_input)
            {
                input.insert_text(&text.replace(['\r', '\n'], ""));
            }
            return;
        }
        if self.modal == Modal::Runtimes {
            if let Some(form) = &mut self.runtime_panel.form {
                form.input_mut()
                    .insert_text(&text.replace(['\r', '\n'], ""));
                self.runtime_panel.clamp_choice();
            }
            return;
        }
        if self.modal == Modal::Permissions {
            if let Some(form) = &mut self.permission_panel.form
                && form.focus == PermissionFormFocus::Pattern
            {
                form.pattern.insert_text(&text.replace(['\r', '\n'], ""));
            }
            return;
        }
        // An open approval owns input; a paste must not land in the
        // composer hidden behind it. Its rejection note takes the paste.
        if self.modal == Modal::None
            && self.current_approval().is_some()
            && let Some(note) = &mut self.approval_panel.note
        {
            note.insert_text(&text.replace(['\r', '\n'], " "));
            return;
        }
        // A question's focused text field takes the paste.
        if self.modal == Modal::None && self.current_question().is_some() {
            self.paste_into_question(text);
            return;
        }
        if self.modal != Modal::None || self.current_approval().is_some() {
            return;
        }
        if !self.session_writable() {
            self.status = "Session is owned by another cookie process; input is disabled.".into();
            return;
        }
        // A paste over a composer selection replaces it, as in any editor;
        // the deletion leaves the cursor in the gap the text fills.
        self.delete_composer_selection();
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        // A file dropped on the terminal pastes as its path: offer to attach
        // it rather than attach it unasked.
        if self.attachments_offered()
            && let Some(path) = super::attachments::pasted_file_path(&normalized)
        {
            self.attach_offer = Some(super::attachments::AttachOffer {
                path,
                pasted: normalized,
                unreadable: None,
            });
            self.modal = Modal::AttachConfirm;
            return;
        }
        self.mutate_input(|input| input.insert_text(&normalized));
    }

    /// Send the composer draft as a prompt. Commands never come from the
    /// composer: they run from the palette only, so every draft, including
    /// one that begins with `/`, is sent verbatim.
    ///
    /// While a run is active, `delivery` decides what happens: Enter steers
    /// the run, Alt+Enter queues a new run behind it. An idle session starts
    /// a run either way.
    pub(in crate::ui) async fn submit_input(&mut self, delivery: InputDelivery) {
        if !self.session_writable() {
            self.status = "Session is owned by another cookie process; input is disabled.".into();
            return;
        }
        if let Some(refusal) = self
            .selected
            .and_then(|id| self.store.sessions.get(&id))
            .and_then(|state| state.acp.refusal())
        {
            self.status = refusal;
            return;
        }
        let uploading = self.draft_uploads();
        if uploading > 0 {
            self.status = match uploading {
                1 => "waiting for 1 upload".into(),
                n => format!("waiting for {n} uploads"),
            };
            return;
        }
        if self.input.as_str().trim().is_empty() && self.attachments.is_empty() {
            // Enter in an empty composer resumes a held session.
            if self.held_banner_text().is_some() {
                self.resume_held();
            }
            return;
        }
        let input = crate::state::ComposerInput {
            text: self.input.as_str().to_owned(),
            files: self.attachments.clone(),
        };
        self.submit_prompt_as(input, delivery).await;
    }

    pub(in crate::ui) async fn submit_prompt(&mut self, input: String) {
        self.submit_prompt_as(
            crate::state::ComposerInput::text(input),
            InputDelivery::Steer,
        )
        .await;
    }

    async fn submit_prompt_as(
        &mut self,
        input: crate::state::ComposerInput,
        delivery: InputDelivery,
    ) {
        let Some(content) = input.content() else {
            return;
        };
        if self.runtime.phase() == RuntimePhase::Loading {
            self.status = "loading runtime snapshot".into();
            return;
        }
        if self.runtime.phase() == RuntimePhase::ErrorRetry && self.runtime.snapshot().is_none() {
            self.status = self
                .runtime
                .durable_explanation()
                .unwrap_or("runtime snapshot unavailable; retry")
                .into();
            return;
        }
        if self.runtime.is_empty() {
            self.status = EMPTY_RUNTIME_GUIDANCE.into();
            return;
        }
        if let Some(selection) = self.new_session_draft.clone() {
            // `/new` may be opened while an existing session remains
            // selected. The draft is the authoritative signal that this
            // first message belongs to a new root.
            self.create_root_session(selection).await;
            if self.new_session_draft.is_some() {
                return;
            }
            // The new session's draft is what this sends.
            self.drop_new_session_draft();
        }
        // With no session on screen, a message starts a new one with the
        // agent and model the composer shows, as `/new` and a first
        // message would.
        if self.selected.is_none()
            && let Some(selection) = self.validated_draft_selection()
            && !self.create_root_session(selection).await
        {
            return;
        }
        let Some(session_id) = self.selected else {
            self.status = "create or select a session first".into();
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        let active_run = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.active_run);
        // A running session uses the draft only for a run this input ends up
        // starting; without one the daemon keeps the session's selection.
        let selection = self.validated_draft_selection();
        let reset_fallback = active_run.is_none() && self.draft_reset_fallback;
        if active_run.is_none() && selection.is_none() {
            self.status = "select a draft agent/model before submitting".into();
            return;
        }
        self.mutate_input(|input| {
            input.take();
        });
        self.attachments.clear();
        // What the user sends shows at the end, followed again however far
        // up they had scrolled.
        self.conversation_scroll.bottom();
        let submitted_id = client_run_id();
        let draft_generation = self.draft_generation;
        if active_run.is_none() {
            self.track_fallback_reset(session_id, &submitted_id);
        }
        self.spawn_rpc(async move {
            // The daemon decides start, steer, or queue atomically; the strip
            // and transcript follow from events, so only the outcome's
            // bookkeeping and a failure's owed text come back here.
            let result = client
                .submit_input(SessionSubmitInputParams {
                    session: session_id,
                    content,
                    mode: delivery,
                    selection,
                    client_run_id: submitted_id.clone(),
                    reset_fallback,
                })
                .await;
            let update = match result {
                Ok(SessionSubmitInputResult::Started { .. }) => RpcUpdate::RunStartFinished {
                    session_id,
                    client_run_id: submitted_id,
                    draft_generation,
                    reset_fallback,
                    input,
                    result: Ok(()),
                },
                Ok(SessionSubmitInputResult::Steered { .. })
                | Ok(SessionSubmitInputResult::Queued { .. }) => RpcUpdate::InputNotStarted {
                    client_run_id: submitted_id,
                    notice: None,
                },
                Ok(SessionSubmitInputResult::Handled { reason }) => RpcUpdate::InputNotStarted {
                    client_run_id: submitted_id,
                    notice: Some(reason),
                },
                Err(error) if active_run.is_none() => RpcUpdate::RunStartFinished {
                    session_id,
                    client_run_id: submitted_id,
                    draft_generation,
                    reset_fallback,
                    input,
                    result: Err(error.to_string()),
                },
                Err(error) => RpcUpdate::SteerFailed {
                    session_id,
                    input,
                    error: error.to_string(),
                },
            };
            let _ = updates.send(update);
        });
    }

    /// The seq of this client's newest pending or queued input in the
    /// viewed session: what Up in an empty composer recalls. The lanes are
    /// pure event reductions inside `SessionState`.
    pub(in crate::ui) fn newest_own_input_seq(&self) -> Option<u64> {
        self.selected_queue_entries()
            .into_iter()
            .filter(PendingQueueEntry::recallable_own)
            .map(|entry| entry.seq)
            .max()
    }

    /// `None` for this client's own input, else a short label for the
    /// client that submitted it.
    fn input_author(&self, origin: Option<&cookie_agent_protocol::EventOrigin>) -> Option<String> {
        if origin == self.client.origin().as_ref() {
            return None;
        }
        Some(origin.map_or_else(|| "unknown client".to_owned(), short_client_label))
    }

    pub(in crate::ui) fn selected_queue_entries(&self) -> Vec<PendingQueueEntry> {
        use crate::state::ProducerMessageStatus;

        let Some(state) = self.selected.and_then(|id| self.store.sessions.get(&id)) else {
            return Vec::new();
        };
        let mut entries = state
            .pending_inputs
            .iter()
            .map(|input| PendingQueueEntry {
                kind: QueueEntryKind::User,
                seq: input.admission_seq,
                accepted_at: input.admitted_at,
                preview: input.text.clone(),
                author: self.input_author(input.origin.as_ref()),
            })
            .collect::<Vec<_>>();
        entries.extend(
            state
                .queued_inputs
                .entries()
                .iter()
                .map(|queued| PendingQueueEntry {
                    kind: QueueEntryKind::Queued,
                    seq: queued.queued_seq,
                    accepted_at: queued.queued_at,
                    preview: crate::state::user_content_text(&queued.content),
                    author: self.input_author(queued.origin.as_ref()),
                }),
        );
        for item in &state.transcript {
            let TranscriptItem::ProducerMessage {
                seq,
                accepted_at,
                message_id,
                producer_owner,
                mode,
                summary,
                status,
                ..
            } = item
            else {
                continue;
            };
            match status {
                ProducerMessageStatus::Pending | ProducerMessageStatus::Admitted => {}
                ProducerMessageStatus::Claimed
                | ProducerMessageStatus::Consumed
                | ProducerMessageStatus::Discarded => continue,
            };
            entries.push(PendingQueueEntry {
                kind: QueueEntryKind::Producer(*message_id),
                seq: *seq,
                accepted_at: *accepted_at,
                preview: crate::ui::transcript::producer_summary(
                    producer_owner,
                    *mode,
                    summary.as_deref(),
                ),
                author: None,
            });
        }
        // Steered inputs reach the model before any queued run starts, so
        // they lead; each group keeps submission order.
        entries.sort_by_key(|entry| (entry.kind == QueueEntryKind::Queued, entry.seq));
        entries
    }

    /// Strip height in rows for the selected session's pending lane: zero
    /// while empty so the layout never leaves a stray border behind.
    pub(in crate::ui) fn queue_strip_height(&self) -> u16 {
        let pending = self.selected_queue_entries();
        if pending.is_empty() {
            return 0;
        }
        // Visible entries plus block borders; the "+N more" folding row
        // shares the entry budget, so the cap never grows past it.
        (pending.len().min(MAX_VISIBLE_QUEUE_ROWS) as u16).saturating_add(2)
    }

    /// Render the pending-input strip between the conversation pane and the
    /// status line. Only user rows can recall input for editing.
    pub(in crate::ui) fn render_queue_strip(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        self.hit_map.queue_entries.clear();
        if area.height == 0 || area.width < 3 {
            return;
        }
        let pending = self.selected_queue_entries();
        if pending.is_empty() {
            return;
        }
        let oldest_age = jiff::Timestamp::now()
            .duration_since(pending[0].accepted_at)
            .as_secs()
            .max(0);
        // An ACP agent without the steering extension takes steered input
        // only with its next turn.
        let unsteerable = self
            .selected
            .and_then(|id| self.store.sessions.get(&id))
            .and_then(|state| state.acp.steers_into_turn(state.run_agent.as_ref()))
            == Some(false);
        let title = truncate_with_ellipsis(
            &format!(
                "Pending · oldest {}{}",
                queue_age_label(oldest_age),
                if unsteerable {
                    " · queued: this agent can't be steered"
                } else {
                    ""
                }
            ),
            usize::from(
                area.width
                    .saturating_sub(2 + 2 * crate::ui::PANEL_TITLE_PAD),
            ),
        );
        let block = crate::ui::panel_block()
            .title(crate::ui::panel_title(Span::styled(
                title,
                self.theme.muted(),
            )))
            .border_style(self.theme.panel_border())
            .style(self.theme.panel());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let entry_rows = inner.height as usize;
        if entry_rows == 0 {
            return;
        }
        // Entries fill the budget; one row folds the remainder into
        // "+N more" so the strip never grows past its cap.
        let shown = if pending.len() > entry_rows {
            entry_rows.saturating_sub(1)
        } else {
            pending.len()
        };
        let overflow = pending.len() - shown;
        let mut lines = Vec::new();
        for (index, entry) in pending.iter().enumerate().take(shown) {
            // ⏳ waits for the next model boundary; ⏭ waits for the run to end.
            let marker = if entry.kind == QueueEntryKind::Queued {
                "⏭"
            } else {
                "⏳"
            };
            let prefix = truncate_with_ellipsis(
                &format!("{marker} {} ", index + 1),
                usize::from(inner.width),
            );
            let author = entry
                .author
                .as_ref()
                .map(|author| format!(" · {author}"))
                .unwrap_or_default();
            let available = usize::from(inner.width)
                .saturating_sub(UnicodeWidthStr::width(prefix.as_str()))
                .saturating_sub(UnicodeWidthStr::width(author.as_str()));
            lines.push(Line::from(vec![
                Span::styled(prefix, self.theme.muted()),
                Span::styled(
                    if available == 0 {
                        String::new()
                    } else {
                        ellipsize_single_line(&entry.preview, available)
                    },
                    self.theme.muted(),
                ),
                Span::styled(author, self.theme.muted()),
            ]));
        }
        if overflow > 0 {
            lines.push(Line::from(Span::styled(
                truncate_with_ellipsis(&format!("+{overflow} more"), usize::from(inner.width)),
                self.theme.muted(),
            )));
        }
        let line_count = lines.len();
        frame.render_widget(Paragraph::new(lines), inner);
        let newest_own = pending
            .iter()
            .filter(|entry| entry.recallable_own())
            .map(|entry| entry.seq)
            .max();
        self.hit_map.queue_entries = (0..line_count)
            .map(|index| {
                let recall_seq = match pending.get(index).filter(|_| index < shown) {
                    Some(entry) => entry.recallable().then_some(entry.seq),
                    None => newest_own,
                };
                QueueEntryHit {
                    rect: Rect::new(
                        inner.x,
                        inner.y.saturating_add(index as u16),
                        inner.width,
                        1,
                    ),
                    index,
                    recall_seq,
                }
            })
            .collect();
    }

    /// Copy text to the system clipboard via an OSC 52 escape written to
    /// the terminal: no platform dependency, and it works over SSH (the
    /// terminal emulator owns the clipboard, not the host). Terminals that
    /// ignore OSC 52 simply leave the clipboard untouched.
    pub(super) fn copy_to_clipboard(&mut self, text: String) {
        let characters = text.chars().count();
        let result = match &self.clipboard_sink {
            ClipboardSink::Osc52 => io::stdout()
                .lock()
                .write_all(osc52_sequence(&text).as_bytes())
                .and_then(|()| io::stdout().flush()),
            #[cfg(test)]
            ClipboardSink::Capture(copied) => {
                copied.lock().expect("clipboard capture").push(text);
                Ok(())
            }
        };
        self.status = match result {
            Ok(()) => format!("copied {characters} characters to the clipboard"),
            Err(error) => format!("clipboard write failed: {error}"),
        };
    }

    /// Prepend restored input to the composer, preserving FIFO order for
    /// multiple entries: its text ahead of the draft's, and its files ahead
    /// of the draft's attachments. Never called with an empty batch.
    pub(super) fn restore_composer(&mut self, inputs: Vec<crate::state::ComposerInput>) {
        debug_assert!(!inputs.is_empty());
        let mut files = Vec::new();
        let mut texts = Vec::new();
        for input in inputs {
            if !input.text.is_empty() || input.files.is_empty() {
                texts.push(input.text);
            }
            files.extend(input.files);
        }
        for artifact in std::mem::take(&mut self.attachments) {
            files.push(artifact);
        }
        let mut seen = std::collections::HashSet::new();
        files.retain(|artifact| seen.insert(artifact.sha256.clone()));
        self.attachments = files;
        if texts.is_empty() {
            return;
        }
        let mut restored = texts.join("\n");
        let existing = self.input.as_str();
        if !existing.is_empty() {
            restored.push('\n');
            restored.push_str(existing);
        }
        self.mutate_input(|input| input.set_buffer(restored));
    }

    /// Restore any voided pending inputs of the viewed session into the
    /// composer: run-end casualties and recalls that resolved while another
    /// session was being viewed. The store holds them until this drain.
    pub(super) fn restore_voided_inputs(&mut self) {
        let Some(session_id) = self.selected else {
            return;
        };
        let inputs = self
            .store
            .take_voided_inputs(session_id, self.client.origin().as_ref());
        if inputs.is_empty() {
            return;
        }
        self.restore_composer(inputs);
        self.status = "unsent message restored to the composer".into();
    }

    /// Take back this client's newest pending or queued input into the
    /// composer (Up in an empty composer, or the strip's overflow row).
    pub(in crate::ui) fn recall_newest_pending(&mut self) {
        match self.newest_own_input_seq() {
            Some(seq) => self.recall_input(seq),
            None => self.status = "no pending message of yours to recall".into(),
        }
    }

    /// Take back this client's pending or queued input `seq` so its text
    /// returns to the composer for editing (`session.recall_input`). The
    /// recall event removes the entry from the strip itself.
    pub(in crate::ui) fn recall_input(&mut self, seq: u64) {
        let Some(session_id) = self.selected else {
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let update = match client
                .recall_input(SessionRecallInputParams {
                    session: session_id,
                    seq,
                })
                .await
            {
                Ok(SessionRecallInputResult::Recalled { content }) => RpcUpdate::SteerRecalled {
                    session_id,
                    input: crate::state::ComposerInput::of(&content),
                },
                // The lane raced ahead (a promotion or run start landed
                // first): nothing is owed; the strip is already catching up.
                Ok(SessionRecallInputResult::Gone) => {
                    RpcUpdate::Notice("that message is no longer pending".to_owned())
                }
                Err(error) => RpcUpdate::failure(&error),
            };
            let _ = updates.send(update);
        });
    }

    /// Open the copy/revert/fork menu for a clicked user-message row. The
    /// message text is captured now: a rebuild (e.g. a concurrent revert)
    /// can change the transcript before the action runs.
    pub(super) fn open_user_menu(&mut self, hit: UserMessageHit) {
        let Some(session_id) = self.selected else {
            return;
        };
        // Its text and a line for each of its files, as a copy reads it.
        let text = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.user_message_text(hit.seq));
        let Some(text) = text else {
            self.status = "message is no longer in the visible branch".into();
            return;
        };
        self.open_message_menu(session_id, CutPoint::UserMessage { seq: hit.seq, text });
    }

    /// Open the revert/fork menu of the reply that ends with the assistant
    /// block `item_id`, cutting where the transcript says now.
    pub(in crate::ui) fn open_reply_menu(&mut self, item_id: u64) {
        let Some(session_id) = self.selected else {
            return;
        };
        let Some(point) = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.reply_point(item_id))
        else {
            self.status = "reply is no longer in the visible branch".into();
            return;
        };
        self.open_message_menu(session_id, point);
    }

    /// Ask to revert to before the compaction committed at `seq`.
    pub(super) fn confirm_compaction_revert(&mut self, seq: u64) {
        let Some(session_id) = self.selected else {
            return;
        };
        let Some(target) = self
            .store
            .sessions
            .get(&session_id)
            .and_then(|state| state.compaction_point(seq))
        else {
            self.status = "compaction is no longer in the visible branch".into();
            return;
        };
        self.user_menu = Some(UserMenuState { session_id, target });
        self.modal = Modal::RevertConfirm;
    }

    fn open_message_menu(&mut self, session_id: SessionId, target: CutPoint) {
        self.user_menu = Some(UserMenuState { session_id, target });
        self.picker_state.select(Some(0));
        self.modal = Modal::UserMessage;
    }

    /// The open message menu's rows.
    pub(in crate::ui) fn user_menu_actions(&self) -> Vec<(MenuAction, &'static str)> {
        self.user_menu
            .as_ref()
            .map(|menu| menu_actions(&menu.target))
            .unwrap_or_default()
    }

    pub(super) async fn handle_user_menu_key(&mut self, key: KeyEvent) {
        let actions = self.user_menu_actions();
        let count = actions.len();
        match key.code {
            KeyCode::Esc => {
                self.modal = Modal::None;
                self.user_menu = None;
            }
            KeyCode::Up => {
                move_picker_selection(&mut self.picker_state, count, true);
            }
            KeyCode::Down => {
                move_picker_selection(&mut self.picker_state, count, false);
            }
            KeyCode::Enter => {
                self.choose_picker_entry(self.picker_state.selected().unwrap_or(0))
                    .await;
            }
            KeyCode::Char(letter) => {
                let action = match letter {
                    'c' => MenuAction::Copy,
                    'r' => MenuAction::Revert,
                    'f' => MenuAction::Fork,
                    _ => return,
                };
                if let Some(index) = actions.iter().position(|(entry, _)| *entry == action) {
                    self.activate_user_menu_entry(index);
                }
            }
            _ => {}
        }
    }

    /// Run one menu row: copy, revert (behind its confirm guard), or fork.
    pub(super) fn activate_user_menu_entry(&mut self, index: usize) {
        let Some(menu) = self.user_menu.clone() else {
            self.modal = Modal::None;
            return;
        };
        let Some((action, _)) = menu_actions(&menu.target).get(index).copied() else {
            return;
        };
        match action {
            MenuAction::Copy => {
                self.modal = Modal::None;
                self.user_menu = None;
                if let Some(text) = menu.target.text() {
                    self.copy_to_clipboard(text.to_owned());
                }
            }
            MenuAction::Revert => self.modal = Modal::RevertConfirm,
            MenuAction::Fork => self.modal = Modal::ForkConfirm,
        }
    }

    pub(super) async fn handle_revert_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                self.answer_revert_confirm(ConfirmButton::Cancel);
            }
            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                self.answer_revert_confirm(ConfirmButton::Confirm);
            }
            _ => {}
        }
    }

    /// Answer the revert or fork guard from its hotkeys or buttons: confirm
    /// dispatches the revert or the fork, cancel backs out to the message
    /// menu (a compaction's guard, opened from its button, just closes).
    pub(super) fn answer_revert_confirm(&mut self, button: ConfirmButton) {
        if button == ConfirmButton::Cancel {
            if self
                .user_menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.target, CutPoint::Compaction { .. }))
            {
                self.modal = Modal::None;
                self.user_menu = None;
            } else {
                self.modal = Modal::UserMessage;
            }
            return;
        }
        let fork = self.modal == Modal::ForkConfirm;
        self.modal = Modal::None;
        if let Some(menu) = self.user_menu.take() {
            if fork {
                self.dispatch_session_fork(menu);
            } else {
                self.dispatch_session_revert(menu);
            }
        }
    }

    /// Revert the session to the menu's point
    /// ([`CutPoint::through_seq`]), removing every later event from the
    /// log. The `rewound` notification drives the transcript rebuild. On
    /// success a reverted message's text restores into the composer for
    /// editing and resending.
    pub(super) fn dispatch_session_revert(&mut self, menu: UserMenuState) {
        let through_seq = menu.target.through_seq();
        let session_id = menu.session_id;
        let text = menu.target.text().map(str::to_owned);
        // The revert names the tip this view shows: if another client added
        // to the session since, the daemon refuses instead of deleting it.
        let Some(expected_last_seq) = self
            .store
            .sessions
            .get(&session_id)
            .map(|state| state.last_seq)
        else {
            self.status = "session is not loaded".into();
            return;
        };
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let message = match client
                .revert_session(SessionRevertParams {
                    session: session_id,
                    through_seq,
                    expected_last_seq,
                })
                .await
            {
                Ok(result) => {
                    let text = text.map(|text| result.instructions_override.unwrap_or(text));
                    let _ = updates.send(RpcUpdate::Reverted { session_id, text });
                    return;
                }
                Err(error) if error.is(&cookie_agent_protocol::errors::STALE_REVERT) => {
                    "revert refused: the session changed since you opened this menu; \
                     review the new turns and revert again"
                        .to_owned()
                }
                Err(error) => format!("revert failed: {error}"),
            };
            let _ = updates.send(RpcUpdate::Status(message));
        });
    }

    /// Fork the session at the menu's point ([`CutPoint::through_seq`]),
    /// then switch to the new session. A fork at a user message leaves the
    /// message out and puts its text in the fork's composer, for editing
    /// there.
    pub(super) fn dispatch_session_fork(&mut self, menu: UserMenuState) {
        let session_id = menu.session_id;
        let through_seq = menu.target.through_seq();
        let text = menu.target.text().map(str::to_owned);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let message = match client
                .fork_session(SessionForkParams {
                    session: session_id,
                    through_seq,
                    client_fork_id: cookie_agent_protocol::ClientForkId::new(
                        client_run_id().as_str(),
                    )
                    .expect("a client run id is a valid fork id"),
                })
                .await
            {
                Ok(result) => {
                    let _ = updates.send(RpcUpdate::Forked {
                        forked: result.session,
                        text,
                    });
                    return;
                }
                Err(error) => format!("fork failed: {error}"),
            };
            let _ = updates.send(RpcUpdate::Status(message));
        });
    }

    pub(super) fn render_user_menu(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        paint_panel(frame, area, &self.theme);
        let actions = self.user_menu_actions();
        let entries = actions
            .iter()
            .map(|(action, description)| {
                let action = match action {
                    MenuAction::Copy => "copy",
                    MenuAction::Revert => "revert",
                    MenuAction::Fork => "fork",
                };
                format!("{action} — {description}")
            })
            .collect();
        let keys = actions
            .iter()
            .map(|(action, _)| match action {
                MenuAction::Copy => "c",
                MenuAction::Revert => "r",
                MenuAction::Fork => "f",
            })
            .collect::<Vec<_>>()
            .join("/");
        let title = match self.user_menu.as_ref().map(|menu| &menu.target) {
            Some(CutPoint::ReplyEnd { .. }) => "Reply actions",
            _ => "Message actions",
        };
        self.render_picker(
            frame,
            title,
            entries,
            None,
            area,
            Some(&format!("↑↓ move · enter/{keys}: run · esc: close")),
        );
    }

    pub(super) fn render_revert_confirm(&mut self, frame: &mut ratatui::Frame, screen: Rect) {
        let Some(menu) = self.user_menu.as_ref() else {
            return;
        };
        let theme = &self.theme;
        let fork = self.modal == Modal::ForkConfirm;
        let body = |width: u16| {
            let (heading, note) = match &menu.target {
                CutPoint::UserMessage { .. } if fork => (
                    "Edit this message in a new session?",
                    "A new session starts with the conversation up to before this \
                     message, and its text goes into that session's composer so you can \
                     edit and resend. This session stays as it is.",
                ),
                CutPoint::Text { .. } if fork => (
                    "Fork a new session from this message?",
                    "A new session starts with the conversation up to this message, \
                     where its turn ends as interrupted, and opens. This session stays \
                     as it is.",
                ),
                _ if fork => (
                    "Fork a new session from this reply?",
                    "A new session starts with the conversation up to the end of this \
                     reply, and opens. This session stays as it is.",
                ),
                CutPoint::UserMessage { .. } => (
                    "Revert to before this message?",
                    "This message and everything after it will be removed from the \
                     conversation. Its text goes back into the composer so you can edit \
                     and resend. To keep both versions, fork instead.",
                ),
                CutPoint::ReplyEnd { .. } => (
                    "Revert to the end of this reply?",
                    "Everything after this reply will be removed from the conversation. \
                     To keep both versions, fork instead.",
                ),
                CutPoint::Text { .. } => (
                    "Revert to this message?",
                    "Everything after this message will be removed from the \
                     conversation, and its turn ends here as interrupted. To keep both \
                     versions, fork instead.",
                ),
                CutPoint::Compaction { .. } => (
                    "Revert to before this compaction?",
                    "The compaction and everything after it will be removed from the \
                     conversation, and the model reads the conversation it summarized \
                     again.",
                ),
            };
            let mut lines = vec![Line::styled(heading, theme.heading()), Line::default()];
            if let Some(text) = menu.target.text() {
                lines.extend(quoted_user_message(text, width, theme));
                lines.push(Line::default());
            }
            lines.extend(wrapped_line(Line::styled(note, theme.muted_text()), width));
            lines
        };
        self.hit_map.confirm_buttons = render_confirm_panel(
            frame,
            screen,
            if fork {
                "Fork conversation"
            } else {
                "Revert conversation"
            },
            body,
            theme,
        );
    }

    pub(in crate::ui) async fn run_command(&mut self, command: SlashCommand) {
        match command {
            SlashCommand::Quit => self.should_quit = true,
            SlashCommand::ShowAgentPanel => {
                self.agent_panel_mode = AgentPanelMode::Shown;
                self.status = "agent panel always shown for this root session".into();
            }
            SlashCommand::HideAgentPanel => {
                self.agent_panel_mode = AgentPanelMode::Hidden;
                self.status = "agent panel always hidden for this root session".into();
            }
            SlashCommand::AutoAgentPanel => {
                self.agent_panel_mode = AgentPanelMode::Auto;
                self.status = "agent panel follows delegated agents".into();
            }
            SlashCommand::TranscriptReduced => self.set_transcript_mode(
                cookie_agent_client_state::transcript_mode::TranscriptMode::Reduced,
            ),
            SlashCommand::TranscriptFull => self.set_transcript_mode(
                cookie_agent_client_state::transcript_mode::TranscriptMode::Full,
            ),
            SlashCommand::New => {
                if self.runtime.is_empty() {
                    self.status = EMPTY_RUNTIME_GUIDANCE.into();
                    return;
                }
                self.new_session_draft =
                    self.draft_selection_for_preset(self.selected_preset.as_deref(), None);
                self.draft_permissions = DraftPermissions::default();
                self.draft_agent_options.clear();
                self.draft_runtimes = None;
                self.follow_composer_slot();
                // The conversation pane now shows the fresh session; a drag
                // selection addresses lines of the one it replaced.
                if matches!(self.selection, Some(TextSelection::Conversation { .. })) {
                    self.selection = None;
                }
                self.open_selection_modal(Modal::Agents);
                if self.modal == Modal::Agents {
                    self.status = "Select the agent for the new root session.".into();
                }
            }
            SlashCommand::Agent => self.open_selection_modal(Modal::Agents),
            SlashCommand::Options => self.open_agent_options(),
            SlashCommand::Model => {
                self.open_selection_modal(Modal::Models);
                // Only the palette's `/model` continues on to the variant
                // step; the title's model segment keeps its one-step picker.
                self.model_then_variant = self.modal == Modal::Models;
            }
            SlashCommand::Preset => {
                self.modal = Modal::Presets;
                self.picker_state.select(Some(0));
                self.status =
                    "Select the preset for the next root run and future new sessions.".into();
            }
            SlashCommand::Connect => {
                self.clear_connect_secrets();
                self.modal = Modal::ConnectProviders;
                self.provider_search.reset();
                self.picker_state.select(Some(0));
                if self.providers.is_empty() {
                    self.status = "No providers are available in the runtime snapshot.".into();
                } else {
                    self.status = "Search providers, then press Down or Tab to choose one.".into();
                }
            }
            SlashCommand::Mcp => self.open_mcp_panel(None),
            SlashCommand::Background => self.open_background_panel(),
            SlashCommand::Plugins => self.open_plugin_panel(),
            SlashCommand::Agents => self.open_agent_documents_panel(),
            SlashCommand::Config => self.open_config_panel(),
            SlashCommand::Restart => self.open_restart_confirm(),
            SlashCommand::Onboard => self.open_onboarding_panel(),
            SlashCommand::Memory => self.open_memory_panel(),
            SlashCommand::Cron => self.open_cron_panel(),
            SlashCommand::CronNew => self.schedule_in_session(),
            SlashCommand::Webhooks => self.open_webhook_panel(),
            SlashCommand::WebhooksNew => self.webhook_for_session(),
            SlashCommand::Forwards => self.open_forward_panel(),
            SlashCommand::Project => self.open_project_picker(),
            SlashCommand::Runtime => {
                if self.new_session_draft.is_some() {
                    // The draft's runtimes, opened now so their status shows
                    // before the session exists.
                    self.modal = Modal::Runtimes;
                    self.runtime_panel.form = None;
                    self.materialize_draft_runtimes();
                    self.poll_runtimes();
                } else if self.selected.is_none() {
                    self.status =
                        "start a new session (/new) or select one to manage its runtimes".into();
                } else {
                    self.modal = Modal::Runtimes;
                    self.runtime_panel.form = None;
                    self.runtime_panel.group_focus = None;
                    self.poll_runtimes();
                    self.load_session_tools();
                }
            }
            SlashCommand::Permissions => {
                if self.new_session_draft.is_some() {
                    // The draft's own rules, previewed against its agent:
                    // never the session still selected behind the draft.
                    self.modal = Modal::Permissions;
                    self.permission_panel.begin_load();
                    self.permission_panel.draft = true;
                    self.load_permission_preview();
                } else if self.selected.is_none() {
                    self.status = "select a session before editing permissions".into();
                } else {
                    self.modal = Modal::Permissions;
                    self.permission_panel.begin_load();
                    self.load_permissions();
                }
            }
            SlashCommand::Usage => {
                self.modal = Modal::Usage;
                self.load_usage();
            }
            SlashCommand::CopyId => match self.viewed_session() {
                Some(session) => {
                    self.copy_to_clipboard(session.to_string());
                    if !self.status.starts_with("clipboard write failed") {
                        self.status = format!("copied the session ID {session}");
                    }
                }
                None => self.status = "open a session to copy its ID".into(),
            },
            SlashCommand::About => {
                self.modal = Modal::About;
                self.about_panel.scroll = 0;
            }
            SlashCommand::Sessions => {
                self.modal = Modal::Sessions;
                self.session_search.reset();
                self.picker_state.select(Some(0));
            }
            SlashCommand::Cancel => self.cancel_active_run(),
        }
    }

    /// Shows agent work as `mode` in every transcript and saves it as the
    /// `transcript` key of `tui.toml`. A failed save keeps the mode until the
    /// TUI exits, and the status says why it was not saved.
    pub(in crate::ui) fn set_transcript_mode(
        &mut self,
        mode: cookie_agent_client_state::transcript_mode::TranscriptMode,
    ) {
        self.tui_config.transcript = mode;
        if mode == cookie_agent_client_state::transcript_mode::TranscriptMode::Reduced {
            // Every work row folds again.
            for blocks in self.expanded_blocks.values_mut() {
                blocks.retain(|id| !matches!(id, crate::ui::transcript::BlockId::Work { .. }));
            }
        }
        let saved = self
            .transcript_config_path
            .as_deref()
            .map_or(Ok(()), |path| crate::config::save_transcript_to(path, mode));
        self.status = match saved {
            Ok(()) => format!("transcript: {}", mode.name()),
            Err(error) => format!("transcript: {} (not saved: {error})", mode.name()),
        };
    }

    /// The time live work rows count their elapsed time to.
    pub(in crate::ui) fn transcript_now(&self) -> jiff::Timestamp {
        #[cfg(test)]
        if let Some(now) = self.fixed_now {
            return now;
        }
        jiff::Timestamp::now()
    }

    /// View-only threshold change: the TOML is not rewritten and hidden rows
    /// stay in the session projection.
    pub(in crate::ui) fn set_event_level(&mut self, level: crate::state::EventLevel) {
        self.tui_config.minimum_event_level = level;
        self.status = format!("diagnostic event filter: {}", level.name());
    }

    /// Run a user-invocable skill with free-form arguments. A pending
    /// new-session draft is honored by `submit_prompt`, which creates the
    /// root session before sending.
    pub(in crate::ui) async fn invoke_skill(&mut self, name: String, args: String) {
        let Some(session_id) = self.selected else {
            self.status = "select a session before invoking a skill".into();
            return;
        };
        match self
            .client
            .get_skill(cookie_agent_protocol::SkillsGetParams {
                session: session_id,
                name: name.clone(),
                args: args.clone(),
            })
            .await
        {
            Ok(result) if result.skill.user_invocable => {
                self.submit_prompt(cookie_agent_protocol::encode_skill_submission(&name, &args))
                    .await;
            }
            Ok(_) => self.status = "skill is not user-invocable".into(),
            Err(error) => self.status = format!("load skill failed: {error}"),
        }
    }

    pub(super) async fn compact_selected_session(&mut self, focus: Option<String>) {
        let Some(session_id) = self.selected else {
            self.status = "select a session before compacting context".into();
            return;
        };
        let focus = match focus.map(SafeDisplayText::new).transpose() {
            Ok(focus) => focus,
            Err(_) => {
                self.status = "compaction focus must be control-free and at most 1024 bytes".into();
                return;
            }
        };
        self.status = match self
            .client
            .compact_session(SessionCompactParams {
                session: session_id,
                focus,
            })
            .await
        {
            Ok(result) if result.compacted => "context compacted".into(),
            Ok(result) if result.cancellation_reason.is_some() => {
                result.cancellation_reason.expect("reason is present")
            }
            Ok(_) => "context did not require or could not produce a smaller checkpoint".into(),
            Err(error) => format!("context compaction failed: {error}"),
        };
    }
}

/// Lines a revert guard quotes of the reverted message.
const REVERT_QUOTE_LINES: usize = 3;

/// The message as the transcript draws a user turn: a `│` gutter in the
/// user color, wrapped to `width`, and cut with an ellipsis after
/// [`REVERT_QUOTE_LINES`] lines. Whitespace runs flatten to single spaces.
fn quoted_user_message(text: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let gutter = "│ ";
    let text_width = width.saturating_sub(2);
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut lines = wrapped_line(Line::styled(flat, theme.body()), text_width);
    if lines.len() > REVERT_QUOTE_LINES {
        lines.truncate(REVERT_QUOTE_LINES);
        if let Some(last) = lines.last_mut() {
            let content = last
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            *last = Line::styled(
                truncate_with_ellipsis(
                    &format!("{}…", content.trim_end()),
                    usize::from(text_width),
                ),
                theme.body(),
            );
        }
    }
    lines
        .into_iter()
        .map(|mut line| {
            line.spans.insert(0, Span::styled(gutter, theme.user()));
            line
        })
        .collect()
}

/// A short label for another client's origin: `client:tui-0192f3a4…` shows
/// as `tui-0192f3`.
fn short_client_label(origin: &cookie_agent_protocol::EventOrigin) -> String {
    let slug = origin
        .as_str()
        .strip_prefix("client:")
        .unwrap_or(origin.as_str());
    match slug.rsplit_once('-') {
        Some((kind, instance)) if instance.len() > 6 => format!("{kind}-{}", &instance[..6]),
        _ => slug.to_owned(),
    }
}
