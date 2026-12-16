//! Pointer targets: the one resolver that turns a cell into the element a
//! click acts on and a hover highlights, the click dispatch over it, and the
//! hover paint pass.

use super::*;

impl App {
    /// Resolve the element under a point. Overlay *ownership* comes from
    /// current state, never from hit-map geometry: an overlay that opened
    /// since the last frame still owns the pointer (its geometry may not
    /// exist yet), and one that just closed leaves content geometry
    /// underneath intact. Each overlay branch therefore always returns —
    /// geometry only picks the element within the panel, never whether the
    /// panel owns the point. Content follows in click priority order.
    pub(in crate::ui) fn pointer_target_at(&self, column: u16, row: u16) -> Option<PointerTarget> {
        let over = |rect: Rect| contains(rect, column, row);
        let hits = &self.hit_map;
        if self.command_palette_visible() {
            return hits
                .palette_rows
                .iter()
                .find(|hit| over(hit.rect))
                .map(|hit| PointerTarget::PaletteRow(hit.index));
        }
        if self.modal != Modal::None {
            return self.modal_target_at(over);
        }
        if self.current_approval().is_some() {
            if let Some(hit) = hits.approval_actions.iter().find(|hit| over(hit.rect)) {
                return Some(PointerTarget::ApprovalAction(hit.choice));
            }
            return hits
                .approval_details
                .filter(|rect| over(*rect))
                .map(|_| PointerTarget::ApprovalDetails);
        }
        // The question panel takes the keyboard only; nothing under it is
        // a target while it is up.
        if self.current_question().is_some() {
            return None;
        }
        // A goal that went away since the last frame leaves no target
        // behind on its stale bar geometry.
        if self.goal_bar_visible()
            && let Some((_, action)) = hits.goal_actions.iter().find(|(rect, _)| over(*rect))
        {
            return Some(PointerTarget::GoalAction(*action));
        }
        if self.projected_goal().is_some() && hits.goal_shortcut.is_some_and(over) {
            return Some(PointerTarget::GoalDetailsShortcut);
        }
        if hits.restart_banner.is_some_and(over) {
            return Some(PointerTarget::RestartBanner);
        }
        if self.reconnecting && hits.ux.reconnect_retry.is_some_and(over) {
            return Some(PointerTarget::ReconnectRetry);
        }
        if hits.ux.waiting_badge.is_some_and(over) {
            return Some(PointerTarget::WaitingBadge);
        }
        if let Some((_, root, chip)) = hits.ux.sidebar_chips.iter().find(|(rect, ..)| over(*rect)) {
            return Some(PointerTarget::SidebarChip(*root, *chip));
        }
        if let Some((_, root)) = hits
            .ux
            .sidebar_chevrons
            .iter()
            .find(|(rect, _)| over(*rect))
        {
            return Some(PointerTarget::SidebarChevron(*root));
        }
        if let Some((_, _, session)) = hits
            .ux
            .sidebar_subagents
            .iter()
            .find(|(rect, ..)| over(*rect))
        {
            return Some(PointerTarget::SidebarSubagent(*session));
        }
        if self.resume_failed().is_some() && hits.ux.resume_retry.is_some_and(over) {
            return Some(PointerTarget::ResumeRetry);
        }
        if let Some((_, session_id)) = hits.ux.sidebar_rows.iter().find(|(rect, _)| over(*rect)) {
            return Some(PointerTarget::SidebarSession(*session_id));
        }
        if hits.held_resume.is_some_and(over) {
            return Some(PointerTarget::HeldResume);
        }
        if hits.ux.archived_unarchive.is_some_and(over) {
            return Some(PointerTarget::Unarchive);
        }
        if hits.background_bar.is_some_and(over) {
            return Some(PointerTarget::BackgroundBar);
        }
        if let Some((_, action)) = hits.onboarding.notice.iter().find(|(rect, _)| over(*rect)) {
            return Some(PointerTarget::OnboardingNotice(*action));
        }
        if hits.permission_mode.is_some_and(&over) {
            return Some(PointerTarget::PermissionMode);
        }
        if let Some((_, session_id)) = hits.ux.start_rows.iter().find(|(rect, _)| over(*rect)) {
            return Some(PointerTarget::StartSession(*session_id));
        }
        if hits.session_cost.is_some_and(over) {
            return Some(PointerTarget::SessionCost);
        }
        if hits.session_cache.is_some_and(over) {
            return Some(PointerTarget::SessionCache);
        }
        if hits.project_label.is_some_and(over) {
            return Some(PointerTarget::ProjectLabel);
        }
        if hits.event_level_filter.is_some_and(over) {
            return Some(PointerTarget::EventLevelFilter);
        }
        if let Some(hit) = hits.title_segments.iter().find(|hit| over(hit.rect)) {
            return Some(PointerTarget::TitleSegment(hit.segment));
        }
        if let Some(hit) = hits.input.filter(|hit| over(hit.rect)) {
            // The composer's reserved scrollbar column mirrors the
            // conversation's; every other composer cell places the caret.
            if hit.scrollbar.is_some_and(|geometry| over(geometry.track)) {
                return Some(PointerTarget::Scrollbar(ScrollbarTarget::Input));
            }
            return Some(PointerTarget::ComposerText);
        }
        if let Some(hit) = hits.queue_controls.iter().find(|hit| over(hit.rect)) {
            return Some(PointerTarget::QueueControl(hit.index));
        }
        if let Some(hit) = hits.queue_entries.iter().find(|hit| over(hit.rect)) {
            return Some(PointerTarget::QueueEntry(hit.index));
        }
        if hits.queue_more.is_some_and(over) {
            return Some(PointerTarget::QueueMore);
        }
        if hits.new_output.is_some_and(over) {
            return Some(PointerTarget::NewOutput);
        }
        // The scrollbar column is reserved from content and block hit
        // regions; it is a target only while there is a thumb to move.
        if hits.scrollbar.is_some_and(over) && self.scrollbar_geometry.is_some() {
            return Some(PointerTarget::Scrollbar(ScrollbarTarget::Conversation));
        }
        if hits.conversation.is_some_and(over)
            && let Some(target) = self.transcript_target_at(over)
        {
            return Some(target);
        }
        hits.tree_rows.iter().find(|hit| over(hit.rect)).map(|hit| {
            match hit.expand_rect.filter(|rect| over(*rect)) {
                _ if hit.fold => PointerTarget::TreeFold(hit.session_id),
                Some(_) => PointerTarget::TreeExpand(hit.session_id),
                None => PointerTarget::TreeRow(hit.session_id),
            }
        })
    }

    /// The transcript element under a point inside the conversation
    /// viewport, which bounds every transcript target.
    fn transcript_target_at(&self, over: impl Fn(Rect) -> bool) -> Option<PointerTarget> {
        let hits = &self.hit_map;
        // A file's `↗ open`, a user message's file's among them, opens the
        // file; the rest of its line is what the line is part of.
        if let Some(hit) = hits.blocks.iter().rev().find(|hit| {
            crate::ui::transcript::opens_file(hit.id) && hit.action_rect.is_some_and(&over)
        }) {
            return Some(PointerTarget::FileOpen(hit.id));
        }
        // A name on a work row's media line opens its file.
        if let Some(hit) = hits.blocks.iter().rev().find(|hit| {
            matches!(hit.id, BlockId::SeenMedia { .. }) && hit.action_rect.is_some_and(&over)
        }) {
            return Some(PointerTarget::SeenMedia(hit.id));
        }
        // A URL in the text opens in the browser, wherever its row is.
        if let Some(index) = hits
            .links
            .iter()
            .position(|link| link.rects.iter().copied().any(&over))
        {
            return Some(PointerTarget::TranscriptLink(index));
        }
        // A long user message's fold row shows or folds the rest of it.
        if let Some(hit) = hits.blocks.iter().rev().find(|hit| {
            matches!(hit.id, BlockId::UserMore(_)) && hit.toggle_rect.is_some_and(&over)
        }) {
            return Some(PointerTarget::TranscriptBlock(hit.id));
        }
        // A pending message's retry and edit.
        if let Some(hit) = hits.outgoing.iter().find(|hit| over(hit.rect)) {
            return Some(PointerTarget::Outgoing(hit.index, hit.action));
        }
        // Past user-message rows open the copy/revert/fork menu — never
        // assistant/tool rows, which keep their expand/collapse toggle.
        if let Some(hit) = hits.user_messages.iter().find(|hit| over(hit.rect)) {
            return Some(PointerTarget::UserMessage(hit.seq));
        }
        // A memory URL on a call's title row opens the memory; the rest of
        // the row toggles the call.
        if let Some(hit) = hits
            .blocks
            .iter()
            .rev()
            .find(|hit| hit.link_rect.is_some_and(&over))
        {
            match hit.id {
                BlockId::Tool(call_id) => return Some(PointerTarget::ToolLink(call_id)),
                BlockId::ModelTools => return Some(PointerTarget::DeferredPromptLink),
                _ => {}
            }
        }
        // A running call's background button sits on its title row, which
        // otherwise toggles the call.
        // So does a compaction's revert button on its header row.
        if let Some(target) = hits
            .blocks
            .iter()
            .rev()
            .find(|hit| hit.action_rect.is_some_and(&over))
            .and_then(|hit| match hit.id {
                BlockId::Tool(call_id) => Some(PointerTarget::BackgroundButton(call_id)),
                BlockId::Compaction(seq) => Some(PointerTarget::CompactionRevert(seq)),
                BlockId::Compacting(seq) => Some(PointerTarget::CompactionCancel(seq)),
                BlockId::CompactionFailed(seq) => Some(PointerTarget::CompactionRetry(seq)),
                _ => None,
            })
        {
            return Some(target);
        }
        hits.blocks
            .iter()
            .rev()
            .find(|hit| hit.toggle_rect.is_some_and(&over))
            .map(|hit| PointerTarget::TranscriptBlock(hit.id))
    }

    /// The element under the pointer inside the open modal, which owns
    /// every point while it is up.
    fn modal_target_at(&self, over: impl Fn(Rect) -> bool) -> Option<PointerTarget> {
        let hits = &self.hit_map;
        match self.modal {
            Modal::Config => {
                return hits
                    .config_actions
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, action)| PointerTarget::ConfigAction(*action));
            }
            Modal::RestartConfirm => {
                return hits
                    .restart_choices
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, choice)| PointerTarget::RestartChoice(*choice));
            }
            Modal::GoalDetail => {
                return hits
                    .goal_close
                    .filter(|rect| over(*rect))
                    .map(|_| PointerTarget::GoalClose);
            }
            Modal::Permissions => {
                let permissions = &hits.permissions;
                if permissions.mode.is_some_and(&over) {
                    return Some(PointerTarget::PermissionPanelMode);
                }
                // The rule form owns the panel: only its own effects act.
                let effects: &[(Rect, PermissionEffect)] = if self.permission_panel.form.is_some() {
                    &permissions.form_effects
                } else if self.permission_panel.selected().is_some() {
                    &permissions.effects
                } else {
                    // A row effect sets the selected rule's effect; with no
                    // rule selected the click selects the row instead.
                    &[]
                };
                if let Some((_, effect)) = effects.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::PermissionEffect(*effect));
                }
                if self.permission_panel.form.is_some() {
                    return None;
                }
                return permissions
                    .rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::PermissionRow(*index));
            }
            Modal::Runtimes => {
                let runtimes = &hits.runtimes;
                if let Some((_, view)) = runtimes.tabs.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::RuntimeTab(*view));
                }
                if let Some((_, action)) = runtimes
                    .machine_actions
                    .iter()
                    .find(|(rect, _)| over(*rect))
                {
                    return Some(PointerTarget::MachineAction(*action));
                }
                return runtimes
                    .machine_rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::MachineRow(*index));
            }
            Modal::Onboarding => {
                let onboarding = &hits.onboarding;
                if let Some((_, step)) = onboarding.tabs.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::OnboardingTab(*step));
                }
                return onboarding
                    .actions
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, action)| PointerTarget::OnboardingAction(*action));
            }
            Modal::Cron => {
                let cron = &hits.cron;
                if let Some((_, action)) = cron.actions.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::CronAction(*action));
                }
                if let Some((_, session)) = cron.sessions.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::CronSession(*session));
                }
                return cron
                    .rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::CronRow(*index));
            }
            Modal::Webhooks => {
                let hooks = &hits.webhooks;
                if let Some((_, action)) = hooks.actions.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::WebhookAction(*action));
                }
                if let Some((_, session)) = hooks.sessions.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::WebhookSession(*session));
                }
                if let Some((_, index)) = hooks.events.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::WebhookEvent(*index));
                }
                return hooks
                    .rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::WebhookRow(*index));
            }
            Modal::Memory => {
                let memory = &hits.memory;
                if let Some((_, action)) = memory.actions.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::MemoryAction(*action));
                }
                return memory
                    .rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::MemoryRow(*index));
            }
            // A waiting delete owns the picker: only its answers act.
            Modal::Sessions if self.session_delete.is_some() => {
                return hits
                    .confirm_buttons
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, button)| PointerTarget::ConfirmButton(*button));
            }
            // The title field owns the picker; it is a text field, so
            // nothing in it is a target.
            Modal::Sessions if self.session_rename.is_some() => return None,
            // So does the new-project field.
            Modal::Projects if self.project_create.is_some() => return None,
            Modal::PermissionModes => {
                return hits
                    .ux
                    .mode_rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::PermissionModeRow(*index));
            }
            Modal::Sessions => {
                if let Some((_, action)) = hits
                    .session_picker_actions
                    .iter()
                    .find(|(rect, _)| over(*rect))
                {
                    return Some(PointerTarget::SessionPickerAction(*action));
                }
                if hits.ux.session_empty_scope.is_some_and(&over) {
                    return Some(PointerTarget::SessionPickerEmptyScope);
                }
            }
            Modal::Files => {
                if let Some((_, index)) = hits.files.places.iter().find(|(rect, _)| over(*rect)) {
                    return Some(PointerTarget::FilesPlace(*index));
                }
                return hits
                    .files
                    .rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::FilesRow(*index));
            }
            Modal::Forwards => {
                return hits
                    .forward_rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::ForwardRow(*index));
            }
            Modal::Queue => {
                if let Some(hit) = hits.queue_panel_controls.iter().find(|hit| over(hit.rect)) {
                    return Some(PointerTarget::QueuePanelControl(hit.index));
                }
                return hits
                    .queue_panel_rows
                    .iter()
                    .find(|hit| over(hit.rect))
                    .map(|hit| PointerTarget::QueuePanelRow(hit.index));
            }
            Modal::Background => {
                if let Some((_, index)) = hits.background_stops.iter().find(|(rect, _)| over(*rect))
                {
                    return Some(PointerTarget::BackgroundStop(*index));
                }
                return hits
                    .background_rows
                    .iter()
                    .find(|(rect, _)| over(*rect))
                    .map(|(_, index)| PointerTarget::BackgroundRow(*index));
            }
            _ => {}
        }
        if let Some((_, button)) = hits.confirm_buttons.iter().find(|(rect, _)| over(*rect)) {
            return Some(PointerTarget::ConfirmButton(*button));
        }
        if hits.picker_input.is_some_and(|hit| over(hit.rect)) {
            return Some(PointerTarget::PickerInput);
        }
        if let Some(hit) = hits.picker_rows.iter().find(|hit| over(hit.rect)) {
            return Some(PointerTarget::PickerRow(hit.index));
        }
        if hits.provider_submit.is_some_and(&over) {
            return Some(PointerTarget::ProviderSubmit);
        }
        if hits.provider_cancel.is_some_and(&over) {
            return Some(PointerTarget::ProviderCancel);
        }
        hits.provider_fields
            .iter()
            .find(|hit| over(hit.rect))
            .map(|hit| PointerTarget::ProviderField(hit.focus))
    }

    /// The hover target under a point: the pointer target, unless it is
    /// one of the hover-quiet exemptions.
    pub(in crate::ui) fn hover_target_at(&self, column: u16, row: u16) -> Option<PointerTarget> {
        self.pointer_target_at(column, row)
            .filter(|target| target.is_hoverable())
    }

    /// Recompute the hovered element from the current hit map. Returns true
    /// when the hover target changed (the only case needing a redraw). A
    /// captured scrollbar drag freezes hover until the press is released.
    pub(super) fn update_hover(&mut self, column: u16, row: u16) -> bool {
        if self.scrollbar_drag.is_some() {
            return false;
        }
        let next = self.hover_target_at(column, row);
        if next == self.hover {
            return false;
        }
        self.hover = next;
        // A hover label never covers an error the user has not acted on.
        if self.status_is_error() {
            return true;
        }
        match next {
            Some(PointerTarget::GoalAction(action)) => {
                self.status = format!("Goal: {}", goal::goal_action_label(action));
            }
            Some(PointerTarget::GoalClose) => self.status = "Close goal details".into(),
            _ => {}
        }
        true
    }

    pub(in crate::ui) async fn handle_click(&mut self, column: u16, row: u16) {
        self.handle_click_on(self.pointer_target_at(column, row), column, row)
            .await;
    }

    /// A click at `column`/`row` on `target`, resolved where the press
    /// landed.
    pub(in crate::ui) async fn handle_click_on(
        &mut self,
        target: Option<PointerTarget>,
        column: u16,
        row: u16,
    ) {
        self.handle_click_inner(target, column, row).await;
        self.resume_onboarding();
    }

    async fn handle_click_inner(&mut self, target: Option<PointerTarget>, column: u16, row: u16) {
        if self.command_palette_visible() {
            if let Some(target) = target {
                self.activate_pointer_target(target, column, row).await;
            }
            return;
        }
        if self.modal != Modal::None {
            if self.modal == Modal::Permissions
                && self.permission_panel.form.is_none()
                && target != Some(PointerTarget::PermissionPanelMode)
            {
                self.permission_panel.notice = None;
            }
            match target {
                Some(target) => self.activate_pointer_target(target, column, row).await,
                // A click beside the background or queue panel's rows
                // closes it.
                None if matches!(self.modal, Modal::Background | Modal::Queue) => {
                    self.modal = Modal::None;
                }
                // So does one beside the mode picker's.
                None if self.modal == Modal::PermissionModes => {
                    self.handle_mode_picker_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                }
                None => {}
            }
            return;
        }
        // Any content click past the goal and background bars leaves the
        // goal bar's keyboard focus.
        if self.current_approval().is_none()
            && !matches!(
                target,
                Some(PointerTarget::GoalAction(_) | PointerTarget::BackgroundBar)
            )
        {
            self.goal_focus = None;
        }
        if let Some(target) = target {
            self.activate_pointer_target(target, column, row).await;
        }
    }

    /// Perform a resolved target's click action. `column`/`row` place a
    /// caret or a scrollbar grab within the target.
    async fn activate_pointer_target(&mut self, target: PointerTarget, column: u16, row: u16) {
        match target {
            PointerTarget::PaletteRow(index) => self.activate_palette_row(index).await,
            PointerTarget::GoalClose => {
                self.handle_goal_detail_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            }
            PointerTarget::PermissionPanelMode | PointerTarget::PermissionMode => {
                self.open_mode_picker();
            }
            PointerTarget::PermissionModeRow(index) => self.choose_mode_row(index),
            PointerTarget::StartSession(session_id) => self.open_session(session_id),
            PointerTarget::PermissionEffect(effect) => {
                if let Some(form) = &mut self.permission_panel.form {
                    form.effect = effect;
                    form.focus = PermissionFormFocus::Effect;
                } else if let Some(selected) = self.permission_panel.selected() {
                    self.set_permission_effect(&selected, effect);
                }
            }
            PointerTarget::PermissionRow(index) => {
                self.permission_panel.selection.select(Some(index));
                if self.permission_panel.add_row_selected() {
                    self.open_permission_form();
                }
            }
            PointerTarget::BackgroundRow(index) => self.background_panel.selected = index,
            PointerTarget::ForwardRow(index) => self.forward_panel.selected = index,
            PointerTarget::FilesRow(index) => self.click_files_row(index),
            PointerTarget::FilesPlace(index) => self.click_files_place(index),
            PointerTarget::RuntimeTab(view) => self.show_runtime_view(view),
            PointerTarget::MachineRow(index) => {
                self.runtime_panel.machine_selection.select(Some(index));
            }
            PointerTarget::MachineAction(action) => self.begin_machine_action(action),
            PointerTarget::MemoryRow(index) => {
                self.memory_panel.selection.select(Some(index));
            }
            PointerTarget::MemoryAction(action) => self.activate_memory_action(action),
            PointerTarget::CronRow(index) => self.cron_panel.selection.select(Some(index)),
            PointerTarget::CronAction(action) => self.activate_cron_action(action),
            PointerTarget::CronSession(session) => self.open_cron_session(session),
            PointerTarget::WebhookRow(index) => self.webhook_panel.selection.select(Some(index)),
            PointerTarget::WebhookAction(action) => self.activate_webhook_action(action),
            PointerTarget::WebhookSession(session) => self.open_webhook_session(session),
            PointerTarget::WebhookEvent(index) => self.open_webhook_event(index),
            PointerTarget::OnboardingNotice(action) | PointerTarget::OnboardingAction(action) => {
                self.activate_onboarding_action(action);
            }
            PointerTarget::OnboardingTab(step) => self.show_onboarding_step(step),
            PointerTarget::BackgroundStop(index) => self.stop_background_call(index),
            PointerTarget::ConfirmButton(button) => {
                if matches!(self.modal, Modal::RevertConfirm | Modal::ForkConfirm) {
                    self.answer_revert_confirm(button);
                } else if self.modal == Modal::Sessions {
                    self.answer_session_delete(button);
                } else if self.modal == Modal::AttachConfirm {
                    self.answer_attach_offer(button).await;
                }
            }
            PointerTarget::PickerInput => {
                let Some(hit) = self.hit_map.picker_input else {
                    return;
                };
                let search = match self.modal {
                    Modal::Sessions => &mut self.session_search,
                    Modal::Agents => &mut self.agent_search,
                    Modal::Models => &mut self.model_search,
                    Modal::ConnectProviders => &mut self.provider_search,
                    _ => return,
                };
                search.focus_input();
                search.input_mut().set_cursor_from_display_position(
                    row.saturating_sub(hit.text_rect.y)
                        .min(hit.text_rect.height.saturating_sub(1)),
                    column
                        .saturating_sub(hit.text_rect.x)
                        .min(hit.text_rect.width),
                );
            }
            PointerTarget::PickerRow(index) => self.choose_picker_entry(index).await,
            PointerTarget::SessionPickerAction(action) => {
                self.activate_session_picker_action(action).await;
            }
            PointerTarget::SessionPickerEmptyScope => self.toggle_session_scope(),
            PointerTarget::ProviderSubmit => self.dispatch_provider_connect(),
            PointerTarget::ProviderCancel => self.cancel_connect_form(),
            PointerTarget::ProviderField(focus) => {
                if focus == ProviderFormFocus::AuthMethod {
                    // Clicking the selector mirrors pressing Enter on it:
                    // cycle to the next method, wiping its stale secrets.
                    if let Some(form) = self.provider_form.as_mut() {
                        form.cycle_auth_method(false);
                    }
                } else if let Some(hit) = self
                    .hit_map
                    .provider_fields
                    .iter()
                    .find(|hit| hit.focus == focus)
                    .copied()
                {
                    self.focus_provider_field(hit, column, row);
                }
            }
            PointerTarget::ApprovalAction(choice) => self.answer_approval(choice).await,
            PointerTarget::ApprovalDetails => self.toggle_approval_details(),
            PointerTarget::GoalAction(action) => self.activate_goal_action(action),
            PointerTarget::GoalDetailsShortcut => self.open_goal_detail(),
            PointerTarget::BackgroundBar => self.open_background_panel(),
            PointerTarget::RestartBanner => self.open_restart_confirm(),
            PointerTarget::ReconnectRetry => self.retry_reconnect_now(),
            PointerTarget::ResumeRetry => {
                if let Some(session_id) = self.selected {
                    self.retry_resume(session_id);
                }
            }
            PointerTarget::WaitingBadge => self.open_first_waiting(),
            PointerTarget::SidebarSession(session_id) => self.open_session(session_id),
            PointerTarget::SidebarChip(root, chip) => self.activate_sidebar_chip(root, chip),
            PointerTarget::SidebarChevron(root) => self.toggle_sidebar_root(root),
            PointerTarget::SidebarSubagent(session) => {
                if let Some((_, root, _)) = self
                    .hit_map
                    .ux
                    .sidebar_subagents
                    .iter()
                    .find(|(_, _, candidate)| *candidate == session)
                    .copied()
                {
                    self.open_sidebar_subagent(root, session);
                }
            }
            PointerTarget::HeldResume => self.resume_held(),
            PointerTarget::Unarchive => self.unarchive_viewed(),
            PointerTarget::ConfigAction(action) => self.activate_config_action(action),
            PointerTarget::RestartChoice(choice) => self.answer_restart_confirm(choice),
            PointerTarget::SessionCost | PointerTarget::SessionCache => {
                self.modal = Modal::Usage;
                self.load_usage();
            }
            PointerTarget::ProjectLabel => self.open_project_picker(),
            PointerTarget::EventLevelFilter => self.cycle_event_level_filter(),
            // Agent and model title segments open selectors. The bracketed
            // variant suffix cycles in place and never opens a separate panel.
            PointerTarget::TitleSegment(segment) => match segment {
                TitleSegment::Agent => self.open_selection_modal(Modal::Agents),
                TitleSegment::Model => self.open_selection_modal(Modal::Models),
                TitleSegment::Variant => self.cycle_draft_variant(),
            },
            PointerTarget::ComposerText => {
                let Some(hit) = self.hit_map.input else {
                    return;
                };
                self.input.set_cursor_from_display_position(
                    row.saturating_sub(hit.text_rect.y)
                        .min(hit.text_rect.height.saturating_sub(1)),
                    column
                        .saturating_sub(hit.text_rect.x)
                        .min(hit.text_rect.width),
                );
            }
            PointerTarget::QueueEntry(index) => {
                if let Some(hit) = self
                    .hit_map
                    .queue_entries
                    .iter()
                    .find(|hit| hit.index == index)
                    .copied()
                {
                    self.activate_queue_action(hit.action);
                }
            }
            PointerTarget::QueueControl(index) => {
                if let Some(hit) = self
                    .hit_map
                    .queue_controls
                    .iter()
                    .find(|hit| hit.index == index)
                    .copied()
                {
                    self.activate_queue_control(hit.control);
                }
            }
            PointerTarget::QueueMore => self.open_queue_panel(),
            PointerTarget::NewOutput => self.conversation_scroll.bottom(),
            PointerTarget::QueuePanelRow(index) => {
                self.queue_panel.selected = index;
                if let Some(hit) = self
                    .hit_map
                    .queue_panel_rows
                    .iter()
                    .find(|hit| hit.index == index)
                    .copied()
                {
                    self.activate_queue_panel_row(hit.action);
                }
            }
            PointerTarget::QueuePanelControl(index) => {
                self.queue_panel.selected = index;
                if let Some(hit) = self
                    .hit_map
                    .queue_panel_controls
                    .iter()
                    .find(|hit| hit.index == index)
                    .copied()
                {
                    self.activate_queue_control(hit.control);
                }
            }
            // Both scrollbars behave alike: a press on the thumb captures a
            // drag, a press on the bare track pages to the matching offset —
            // all without moving the text cursor.
            PointerTarget::Scrollbar(target) => {
                let geometry = match target {
                    ScrollbarTarget::Conversation => self.scrollbar_geometry,
                    ScrollbarTarget::Input => self.hit_map.input.and_then(|hit| hit.scrollbar),
                };
                let Some(geometry) = geometry else {
                    return;
                };
                if contains(geometry.thumb, column, row) {
                    self.scrollbar_drag = Some(ScrollbarDrag {
                        grab_row: row.saturating_sub(geometry.thumb.y),
                        target,
                    });
                } else {
                    let offset = geometry.clamp_offset(geometry.offset_for_track_row(row));
                    match target {
                        ScrollbarTarget::Conversation => self.conversation_scroll.scroll_to(offset),
                        ScrollbarTarget::Input => self.input.scroll_to(offset),
                    }
                }
            }
            PointerTarget::Outgoing(index, action) => self.act_on_outgoing(index, action),
            PointerTarget::UserMessage(seq) => {
                if let Some(hit) = self
                    .hit_map
                    .user_messages
                    .iter()
                    .find(|hit| hit.seq == seq)
                    .copied()
                {
                    self.open_user_menu(hit);
                }
            }
            PointerTarget::BackgroundButton(call_id) => self.request_background(call_id),
            PointerTarget::CompactionRevert(seq) => self.confirm_compaction_revert(seq),
            // As Esc twice does: the run a compaction waits in, or the
            // compaction alone.
            PointerTarget::CompactionCancel(_) => self.cancel_active_run(),
            PointerTarget::CompactionRetry(_) => self.compact_selected_session(None),
            PointerTarget::ToolLink(call_id) => self.open_tool_link(call_id),
            PointerTarget::DeferredPromptLink => self.open_deferred_prompt(),
            PointerTarget::FileOpen(id) => self.open_file(id),
            PointerTarget::SeenMedia(id) => self.open_seen(id),
            PointerTarget::TranscriptBlock(id) => self.toggle_block(id),
            PointerTarget::TranscriptLink(index) => {
                if let Some(link) = self.hit_map.links.get(index) {
                    let url = link.url.clone();
                    self.open_in_browser(&url, &url);
                }
            }
            PointerTarget::TreeExpand(session_id) => self.toggle_tree_session(session_id),
            PointerTarget::TreeFold(session_id) => self.toggle_tree_groups(session_id),
            PointerTarget::TreeRow(session_id) => {
                self.tree_cursor = Some(session_id);
                // Watching a descendant changes the conversation/highlight
                // only; the tree root snapshot is retained.
                self.watch_session(session_id);
            }
        }
    }

    /// Hover what is under the pointer in the hit map just drawn: content
    /// that moved under a still pointer changes what a click would hit.
    /// A held button keeps the hover it had: a drag's selection shows
    /// instead.
    pub(super) fn refresh_hover(&mut self) {
        if self.pending_press.is_some() {
            return;
        }
        if let Some((column, row)) = self.pointer {
            self.update_hover(column, row);
        }
    }

    /// A hovered reply footer shows the reply's speed, which it otherwise
    /// leaves out, written over its one row; the whole row is the footer's
    /// hit, so nothing moves under the pointer. A footer that wraps, or that
    /// the speed would not fit, stays as it is.
    fn write_reply_speed(&self, frame: &mut ratatui::Frame, item_id: u64) {
        let Some(text) = self
            .viewed_session()
            .and_then(|session| self.store.sessions.get(&session))
            .and_then(|state| crate::ui::transcript::reply_footer_with_speed(state, item_id))
        else {
            return;
        };
        let Some(row) = self
            .hit_map
            .blocks
            .iter()
            .find(|hit| hit.id == BlockId::ReplyEnd(item_id))
            .and_then(|hit| {
                hit.hover_cells(self.hit_map.conversation)
                    .into_iter()
                    .next()
            })
            .filter(|row| row.height == 1)
        else {
            return;
        };
        if unicode_width::UnicodeWidthStr::width(text.as_str()) >= usize::from(row.width) {
            return;
        }
        let area = row.intersection(frame.area());
        let buffer = frame.buffer_mut();
        buffer.set_style(area, Style::reset());
        for x in area.left()..area.right() {
            buffer[(x, area.y)].set_symbol(" ");
        }
        buffer.set_string(area.x, area.y, text, self.theme.muted());
    }

    /// Patch the hover affordance onto the resolved target's cells. Text
    /// targets get the glaze text style; buttons get the fill-only variant
    /// so their glyphs stay put; transcript blocks and messages get the
    /// block fill; scrollbars take their own accent.
    pub(super) fn apply_hover(&self, frame: &mut ratatui::Frame) {
        let Some(hover) = self.hover else {
            return;
        };
        let text_style = self.theme.hover();
        let fill_style = self.theme.hover_fill();
        let patch = |frame: &mut ratatui::Frame, rect: Rect, style: Style| {
            for y in rect.y..rect.y.saturating_add(rect.height) {
                for x in rect.x..rect.x.saturating_add(rect.width) {
                    if frame.area().contains(Position::new(x, y)) {
                        let cell = &mut frame.buffer_mut()[(x, y)];
                        cell.set_style(style);
                    }
                }
            }
        };
        if let PointerTarget::TranscriptBlock(BlockId::ReplyEnd(item_id)) = hover {
            self.write_reply_speed(frame, item_id);
        }
        let hits = &self.hit_map;
        let one = |rect: Option<Rect>| rect.into_iter().collect::<Vec<_>>();
        let (rects, style) = match hover {
            // The block's own header content cells, minus a background
            // button, are the paint target; the wider hit rect stays the
            // click/toggle target.
            PointerTarget::TranscriptBlock(id) => (
                hits.blocks
                    .iter()
                    .find(|hit| hit.id == id)
                    .map(|hit| hit.hover_cells(hits.conversation))
                    .unwrap_or_default(),
                // An open work row already shows the hover's colour, so its
                // hover sets its text in bold too.
                if matches!(id, BlockId::Work { .. })
                    && self
                        .selected
                        .and_then(|session| self.expanded_blocks.get(&session))
                        .is_some_and(|open| open.contains(&id))
                {
                    self.theme
                        .block_hover()
                        .add_modifier(ratatui::style::Modifier::BOLD)
                } else {
                    self.theme.block_hover()
                },
            ),
            PointerTarget::BackgroundButton(call_id) => (
                one(hits
                    .blocks
                    .iter()
                    .find(|hit| hit.id == BlockId::Tool(call_id))
                    .and_then(|hit| hit.action_rect)
                    .map(|rect| match hits.conversation {
                        Some(viewport) => rect.intersection(viewport),
                        None => rect,
                    })),
                fill_style,
            ),
            PointerTarget::CompactionRevert(seq)
            | PointerTarget::CompactionCancel(seq)
            | PointerTarget::CompactionRetry(seq) => (
                one(hits
                    .blocks
                    .iter()
                    .find(|hit| {
                        hit.id
                            == match hover {
                                PointerTarget::CompactionRevert(_) => BlockId::Compaction(seq),
                                PointerTarget::CompactionCancel(_) => BlockId::Compacting(seq),
                                _ => BlockId::CompactionFailed(seq),
                            }
                    })
                    .and_then(|hit| hit.action_rect)
                    .map(|rect| match hits.conversation {
                        Some(viewport) => rect.intersection(viewport),
                        None => rect,
                    })),
                fill_style,
            ),
            PointerTarget::ToolLink(call_id) => (
                one(hits
                    .blocks
                    .iter()
                    .find(|hit| hit.id == BlockId::Tool(call_id))
                    .and_then(|hit| hit.link_rect)
                    .map(|rect| match hits.conversation {
                        Some(viewport) => rect.intersection(viewport),
                        None => rect,
                    })),
                text_style,
            ),
            PointerTarget::DeferredPromptLink => (
                one(hits
                    .blocks
                    .iter()
                    .find(|hit| hit.id == BlockId::ModelTools)
                    .and_then(|hit| hit.link_rect)
                    .map(|rect| match hits.conversation {
                        Some(viewport) => rect.intersection(viewport),
                        None => rect,
                    })),
                text_style,
            ),
            PointerTarget::TranscriptLink(index) => (
                hits.links
                    .get(index)
                    .map(|link| {
                        link.rects
                            .iter()
                            .map(|rect| match hits.conversation {
                                Some(viewport) => rect.intersection(viewport),
                                None => *rect,
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                text_style,
            ),
            PointerTarget::FileOpen(id) | PointerTarget::SeenMedia(id) => (
                one(hits
                    .blocks
                    .iter()
                    .find(|hit| hit.id == id)
                    .and_then(|hit| hit.action_rect)
                    .map(|rect| match hits.conversation {
                        Some(viewport) => rect.intersection(viewport),
                        None => rect,
                    })),
                text_style,
            ),
            PointerTarget::Outgoing(index, action) => (
                one(hits
                    .outgoing
                    .iter()
                    .find(|hit| hit.index == index && hit.action == action)
                    .map(|hit| hit.rect)),
                fill_style,
            ),
            PointerTarget::UserMessage(seq) => (
                one(hits
                    .user_messages
                    .iter()
                    .find(|hit| hit.seq == seq)
                    .map(|hit| match hits.conversation {
                        Some(viewport) => hit.hover_rect.intersection(viewport),
                        None => hit.hover_rect,
                    })),
                self.theme.block_hover(),
            ),
            PointerTarget::GoalDetailsShortcut => (one(hits.goal_shortcut), text_style),
            PointerTarget::GoalAction(action) => (
                one(hits
                    .goal_actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                if action == GoalBarAction::Details {
                    self.theme.block_hover()
                } else {
                    text_style
                },
            ),
            PointerTarget::GoalClose => (one(hits.goal_close), text_style),
            PointerTarget::PaletteRow(index) => (
                one(hits
                    .palette_rows
                    .iter()
                    .find(|hit| hit.index == index)
                    .map(|hit| hit.rect)),
                text_style,
            ),
            PointerTarget::PermissionPanelMode => (one(hits.permissions.mode), text_style),
            PointerTarget::PermissionEffect(effect) => (
                one(hits
                    .permissions
                    .form_effects
                    .iter()
                    .chain(&hits.permissions.effects)
                    .find(|(_, candidate)| *candidate == effect)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::PermissionRow(index) => {
                (one(indexed_rect(&hits.permissions.rows, index)), text_style)
            }
            PointerTarget::BackgroundRow(index) => {
                (one(indexed_rect(&hits.background_rows, index)), text_style)
            }
            PointerTarget::ForwardRow(index) => {
                (one(indexed_rect(&hits.forward_rows, index)), text_style)
            }
            PointerTarget::FilesRow(index) => {
                (one(indexed_rect(&hits.files.rows, index)), text_style)
            }
            PointerTarget::FilesPlace(index) => {
                (one(indexed_rect(&hits.files.places, index)), text_style)
            }
            PointerTarget::BackgroundStop(index) => {
                (one(indexed_rect(&hits.background_stops, index)), fill_style)
            }
            PointerTarget::RuntimeTab(view) => (
                one(hits
                    .runtimes
                    .tabs
                    .iter()
                    .find(|(_, candidate)| *candidate == view)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::MachineRow(index) => (
                one(indexed_rect(&hits.runtimes.machine_rows, index)),
                text_style,
            ),
            PointerTarget::MachineAction(action) => (
                one(hits
                    .runtimes
                    .machine_actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::MemoryRow(index) => {
                (one(indexed_rect(&hits.memory.rows, index)), text_style)
            }
            PointerTarget::MemoryAction(action) => (
                one(hits
                    .memory
                    .actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::CronRow(index) => {
                (one(indexed_rect(&hits.cron.rows, index)), text_style)
            }
            PointerTarget::CronSession(session) => (
                one(hits
                    .cron
                    .sessions
                    .iter()
                    .find(|(_, candidate)| *candidate == session)
                    .map(|(rect, _)| *rect)),
                text_style,
            ),
            PointerTarget::CronAction(action) => (
                one(hits
                    .cron
                    .actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::WebhookRow(index) => {
                (one(indexed_rect(&hits.webhooks.rows, index)), text_style)
            }
            PointerTarget::WebhookEvent(index) => {
                (one(indexed_rect(&hits.webhooks.events, index)), text_style)
            }
            PointerTarget::WebhookSession(session) => (
                one(hits
                    .webhooks
                    .sessions
                    .iter()
                    .find(|(_, candidate)| *candidate == session)
                    .map(|(rect, _)| *rect)),
                text_style,
            ),
            PointerTarget::WebhookAction(action) => (
                one(hits
                    .webhooks
                    .actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::OnboardingNotice(action) => (
                one(hits
                    .onboarding
                    .notice
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::OnboardingAction(action) => (
                one(hits
                    .onboarding
                    .actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::OnboardingTab(step) => (
                one(hits
                    .onboarding
                    .tabs
                    .iter()
                    .find(|(_, candidate)| *candidate == step)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::PickerRow(index) => (
                one(hits
                    .picker_rows
                    .iter()
                    .find(|hit| hit.index == index)
                    .map(|hit| hit.rect)),
                text_style,
            ),
            PointerTarget::SessionPickerAction(action) => (
                one(hits
                    .session_picker_actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::SessionPickerEmptyScope => {
                (one(hits.ux.session_empty_scope), fill_style)
            }
            PointerTarget::StartSession(session_id) => (
                hits.ux
                    .start_rows
                    .iter()
                    .filter(|(_, row)| *row == session_id)
                    .map(|(rect, _)| *rect)
                    .collect(),
                fill_style,
            ),
            PointerTarget::PermissionModeRow(index) => (
                hits.ux
                    .mode_rows
                    .iter()
                    .filter(|(_, row)| *row == index)
                    .map(|(rect, _)| *rect)
                    .collect(),
                fill_style,
            ),
            PointerTarget::ProviderField(focus) => (
                one(hits
                    .provider_fields
                    .iter()
                    .find(|hit| hit.focus == focus)
                    .map(|hit| hit.text_rect)),
                fill_style,
            ),
            PointerTarget::ProviderSubmit => (one(hits.provider_submit), fill_style),
            PointerTarget::ProviderCancel => (one(hits.provider_cancel), fill_style),
            PointerTarget::ConfirmButton(button) => (
                one(hits
                    .confirm_buttons
                    .iter()
                    .find(|(_, candidate)| *candidate == button)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::ApprovalDetails => (one(hits.approval_details), text_style),
            PointerTarget::ApprovalAction(choice) => (
                one(hits
                    .approval_actions
                    .iter()
                    .find(|hit| hit.choice == choice)
                    .map(|hit| hit.rect)),
                fill_style,
            ),
            PointerTarget::BackgroundBar => (one(hits.background_bar), text_style),
            PointerTarget::RestartBanner => (one(hits.restart_banner), fill_style),
            PointerTarget::ReconnectRetry => (one(hits.ux.reconnect_retry), fill_style),
            PointerTarget::ResumeRetry => (one(hits.ux.resume_retry), fill_style),
            PointerTarget::WaitingBadge => (one(hits.ux.waiting_badge), fill_style),
            PointerTarget::SidebarSession(session_id) => (
                hits.ux
                    .sidebar_rows
                    .iter()
                    .filter(|(_, id)| *id == session_id)
                    .map(|(rect, _)| *rect)
                    .collect(),
                fill_style,
            ),
            PointerTarget::HeldResume => (one(hits.held_resume), fill_style),
            PointerTarget::SidebarChip(root, chip) => (
                hits.ux
                    .sidebar_chips
                    .iter()
                    .filter(|(_, id, kind)| *id == root && *kind == chip)
                    .map(|(rect, ..)| *rect)
                    .collect(),
                fill_style,
            ),
            PointerTarget::SidebarChevron(root) => (
                hits.ux
                    .sidebar_chevrons
                    .iter()
                    .filter(|(_, id)| *id == root)
                    .map(|(rect, _)| *rect)
                    .collect(),
                fill_style,
            ),
            PointerTarget::SidebarSubagent(session) => (
                hits.ux
                    .sidebar_subagents
                    .iter()
                    .filter(|(_, _, id)| *id == session)
                    .map(|(rect, ..)| *rect)
                    .collect(),
                fill_style,
            ),
            PointerTarget::Unarchive => (one(hits.ux.archived_unarchive), fill_style),
            PointerTarget::ConfigAction(action) => (
                one(hits
                    .config_actions
                    .iter()
                    .find(|(_, candidate)| *candidate == action)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::RestartChoice(choice) => (
                one(hits
                    .restart_choices
                    .iter()
                    .find(|(_, candidate)| *candidate == choice)
                    .map(|(rect, _)| *rect)),
                fill_style,
            ),
            PointerTarget::TitleSegment(segment) => (
                one(hits
                    .title_segments
                    .iter()
                    .find(|hit| hit.segment == segment)
                    .map(|hit| hit.rect)),
                text_style,
            ),
            PointerTarget::PermissionMode => (one(hits.permission_mode), text_style),
            PointerTarget::SessionCost => (one(hits.session_cost), text_style),
            PointerTarget::SessionCache => (one(hits.session_cache), text_style),
            PointerTarget::ProjectLabel => (one(hits.project_label), text_style),
            PointerTarget::EventLevelFilter => (one(hits.event_level_filter), text_style),
            PointerTarget::QueueEntry(index) => (
                one(hits
                    .queue_entries
                    .iter()
                    .find(|hit| hit.index == index)
                    .map(|hit| hit.rect)),
                text_style,
            ),
            PointerTarget::QueueControl(index) => (
                one(hits
                    .queue_controls
                    .iter()
                    .find(|hit| hit.index == index)
                    .map(|hit| hit.rect)),
                fill_style,
            ),
            PointerTarget::QueueMore => (one(hits.queue_more), text_style),
            PointerTarget::NewOutput => (one(hits.new_output), text_style),
            PointerTarget::QueuePanelRow(index) => (
                one(hits
                    .queue_panel_rows
                    .iter()
                    .find(|hit| hit.index == index)
                    .map(|hit| hit.rect)),
                text_style,
            ),
            PointerTarget::QueuePanelControl(index) => (
                one(hits
                    .queue_panel_controls
                    .iter()
                    .find(|hit| hit.index == index)
                    .map(|hit| hit.rect)),
                fill_style,
            ),
            // The whole column lights up, rail and thumb alike, wherever on
            // it the pointer rests.
            PointerTarget::Scrollbar(target) => (
                one(match target {
                    ScrollbarTarget::Conversation => self.scrollbar_geometry,
                    ScrollbarTarget::Input => hits.input.and_then(|hit| hit.scrollbar),
                }
                .map(|geometry| geometry.track)),
                self.theme.scrollbar_hover(),
            ),
            PointerTarget::TreeExpand(session_id) => (
                one(hits
                    .tree_rows
                    .iter()
                    .find(|hit| hit.session_id == session_id && !hit.fold)
                    .and_then(|hit| hit.expand_rect)),
                fill_style,
            ),
            PointerTarget::TreeRow(session_id) => (
                one(hits
                    .tree_rows
                    .iter()
                    .find(|hit| hit.session_id == session_id && !hit.fold)
                    .map(TreeRowHit::hover_rect)),
                text_style,
            ),
            PointerTarget::TreeFold(session_id) => (
                one(hits
                    .tree_rows
                    .iter()
                    .find(|hit| hit.session_id == session_id && hit.fold)
                    .map(|hit| hit.rect)),
                text_style,
            ),
            PointerTarget::PickerInput | PointerTarget::ComposerText => return,
        };
        for rect in rects {
            patch(frame, rect, style);
        }
    }
}

/// The rect of the `(rect, index)` hit for `index`, if it rendered.
fn indexed_rect(hits: &[(Rect, usize)], index: usize) -> Option<Rect> {
    hits.iter()
        .find(|(_, candidate)| *candidate == index)
        .map(|(rect, _)| *rect)
}
