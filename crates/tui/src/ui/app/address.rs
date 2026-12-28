//! Where the daemon can be reached
//! (`docs/site/specs/onboarding-address.md`): the `/onboard` panel's last
//! step, and the address the TUI's own links follow. The words and rules
//! are `cookie_agent_client_state::address`.

use cookie_agent_client_state::address::{
    self as rules, AddressAnswer, AddressField, AddressForm, SavedAddress, Tunnel,
};
use cookie_agent_protocol::{AddressCheckParams, AddressCheckResult};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::text::Line;

use super::{App, RpcUpdate, onboarding::OnboardingAction};
use crate::ui::input::InputState;

/// The step's form while the panel is open.
#[derive(Default)]
pub(in crate::ui) struct AddressStep {
    form: AddressForm,
    page: InputState,
    public: InputState,
    /// The address being edited.
    pub(in crate::ui) focus: Option<AddressField>,
    /// The user changed it: it no longer follows the daemon.
    touched: bool,
    tunnel: Tunnel,
    page_check: Option<Check>,
    public_check: Option<Check>,
}

/// A check, and what it found once it is answered: whether the address is
/// good, and why not.
struct Check {
    asked: AddressCheckParams,
    found: Option<(bool, String)>,
}

impl AddressStep {
    pub(super) fn new(saved: SavedAddress) -> Self {
        let form = AddressForm::new(saved, None);
        let mut step = Self::default();
        step.page.set_buffer(form.page_url.clone());
        step.public.set_buffer(form.public_url.clone());
        step.form = form;
        step
    }

    /// What Finish saves; none while the form says what the daemon has.
    pub(super) fn to_save(&self) -> Option<SavedAddress> {
        Some(self.form.wanted()).filter(|wanted| *wanted != self.form.saved)
    }

    /// The addresses the answer has a field for.
    fn fields(&self) -> &'static [AddressField] {
        match self.form.answer {
            AddressAnswer::ThisComputer => &[],
            AddressAnswer::OtherPeople if self.form.own_address => {
                &[AddressField::Page, AddressField::Public]
            }
            AddressAnswer::MyDevices | AddressAnswer::OtherPeople => &[AddressField::Page],
        }
    }

    /// The form's checks: one for each address it has.
    fn checks(&self) -> impl Iterator<Item = (AddressField, AddressCheckParams)> {
        let wanted = self.form.wanted();
        self.fields()
            .iter()
            .filter_map(move |field| Some((*field, wanted.check(*field)?)))
    }

    const fn check_mut(&mut self, field: AddressField) -> &mut Option<Check> {
        match field {
            AddressField::Page => &mut self.page_check,
            AddressField::Public => &mut self.public_check,
        }
    }

    /// Edits the focused address.
    fn edit(&mut self, edit: impl FnOnce(&mut InputState)) {
        self.touched = true;
        match self.focus {
            Some(AddressField::Page) => {
                edit(&mut self.page);
                if self.form.page_url != self.page.as_str() {
                    self.form.page_url = self.page.as_str().to_owned();
                    self.page_check = None;
                }
            }
            Some(AddressField::Public) => {
                edit(&mut self.public);
                if self.form.public_url != self.public.as_str() {
                    self.form.public_url = self.public.as_str().to_owned();
                    self.public_check = None;
                }
            }
            None => {}
        }
    }

    pub(super) fn handle_field_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => self.focus = None,
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = self
                    .fields()
                    .iter()
                    .copied()
                    .find(|field| Some(*field) != self.focus)
                    .or(self.focus);
            }
            _ => self.edit(|input| super::keys::edit_plain_input(input, key)),
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.edit(|input| input.insert_text(text));
    }

    pub(super) fn actions(&self) -> Vec<OnboardingAction> {
        let mut actions = AddressAnswer::ALL.map(OnboardingAction::Answer).to_vec();
        if !self.fields().is_empty() {
            actions.push(OnboardingAction::EditAddress);
        }
        if self.checks().next().is_some() {
            actions.push(OnboardingAction::CheckAddress);
        }
        if self.form.answer == AddressAnswer::OtherPeople {
            actions.push(OnboardingAction::ToggleOwnAddress);
            if self.form.own_address && self.form.listen().is_some() {
                actions.push(OnboardingAction::NextTunnel);
            }
        }
        actions
    }

    /// The step's action for a letter or digit.
    pub(super) fn key_action(character: char) -> Option<OnboardingAction> {
        Some(match character {
            '1' => OnboardingAction::Answer(AddressAnswer::ThisComputer),
            '2' => OnboardingAction::Answer(AddressAnswer::MyDevices),
            '3' => OnboardingAction::Answer(AddressAnswer::OtherPeople),
            'e' => OnboardingAction::EditAddress,
            'c' => OnboardingAction::CheckAddress,
            's' => OnboardingAction::ToggleOwnAddress,
            't' => OnboardingAction::NextTunnel,
            _ => return None,
        })
    }

    pub(super) fn answer(&mut self, answer: AddressAnswer) {
        self.touched = true;
        self.form.answer = answer;
    }

    pub(super) const fn own_address(&self) -> bool {
        self.form.own_address
    }

    pub(super) fn toggle_own_address(&mut self) {
        self.touched = true;
        self.form.own_address ^= true;
    }

    pub(super) fn next_tunnel(&mut self) {
        self.tunnel = match self.tunnel {
            Tunnel::Cloudflared => Tunnel::Funnel,
            Tunnel::Funnel => Tunnel::Cloudflared,
        };
    }

    pub(super) fn edit_first(&mut self) {
        self.focus = self.fields().first().copied();
    }

    pub(super) fn body(&self, theme: &crate::theme::Theme) -> Vec<Line<'static>> {
        let (body, muted) = (theme.body(), theme.muted());
        let form = &self.form;
        let mut lines = vec![Line::styled(rules::QUESTION, body), Line::raw("")];
        for (index, answer) in AddressAnswer::ALL.into_iter().enumerate() {
            let mark = radio(form.answer == answer);
            lines.push(Line::styled(
                format!("{mark} {} {}", index + 1, answer.label()),
                body,
            ));
            lines.push(Line::styled(format!("    {}", answer.about()), muted));
        }
        for field in self.fields() {
            lines.push(Line::raw(""));
            if *field == AddressField::Page {
                self.field_lines(*field, theme, &mut lines);
                if form.page_url.trim().is_empty() {
                    lines.push(Line::styled(rules::NO_ADDRESS_YET, muted));
                    lines.push(Line::styled(format!("  {}", form.serve_command()), body));
                }
            }
        }
        if form.answer != AddressAnswer::OtherPeople {
            return lines;
        }
        if lines.last().is_some_and(|line| line.width() > 0) {
            lines.push(Line::raw(""));
        }
        lines.push(Line::styled(
            format!(
                "{}: {} {}  {} {}",
                rules::PUBLIC_LABEL,
                radio(form.own_address),
                rules::OWN_ADDRESS,
                radio(!form.own_address),
                rules::SAME_ADDRESS
            ),
            body,
        ));
        if !form.own_address {
            lines.push(Line::styled(rules::SAME_WARNING, theme.warning()));
            return lines;
        }
        if let Some(listen) = form.listen() {
            lines.push(Line::styled(rules::own_address_note(&listen), muted));
            lines.push(Line::styled(
                format!("{}: {}", rules::TUNNEL_LABEL, self.tunnel.label()),
                body,
            ));
            lines.extend(
                self.tunnel
                    .lines(&listen)
                    .lines()
                    .map(|line| Line::styled(format!("  {line}"), body)),
            );
            if let Some(note) = self.tunnel.note() {
                lines.push(Line::styled(note, muted));
            }
        }
        self.field_lines(AddressField::Public, theme, &mut lines);
        lines
    }

    /// One address, and what its check found.
    fn field_lines(
        &self,
        field: AddressField,
        theme: &crate::theme::Theme,
        lines: &mut Vec<Line<'static>>,
    ) {
        let (label, input, placeholder, check) = match field {
            AddressField::Page => (
                rules::PAGE_LABEL,
                &self.page,
                rules::PAGE_PLACEHOLDER,
                &self.page_check,
            ),
            AddressField::Public => (
                rules::PUBLIC_URL_LABEL,
                &self.public,
                self.tunnel.placeholder(),
                &self.public_check,
            ),
        };
        let editing = self.focus == Some(field);
        let text = input.as_str();
        lines.push(if editing {
            Line::styled(format!("{label}: {text}▏"), theme.selected())
        } else if text.is_empty() {
            Line::styled(
                format!("{label}: not set, such as {placeholder}"),
                theme.body(),
            )
        } else {
            Line::styled(format!("{label}: {text}"), theme.body())
        });
        match check.as_ref().map(|check| &check.found) {
            None => {}
            Some(None) => lines.push(Line::styled("  Opening the URL…", theme.muted())),
            Some(Some((true, text))) => {
                lines.push(Line::styled(format!("  ✓ {text}"), theme.tool_success()));
            }
            Some(Some((false, text))) => lines.push(Line::styled(
                format!("  ! {text} You can still finish."),
                theme.warning(),
            )),
        }
    }
}

const fn radio(on: bool) -> &'static str {
    if on { "(•)" } else { "( )" }
}

impl App {
    /// Whether the daemon has an address; yes until that is known, so
    /// nothing asks for one it may have.
    pub(in crate::ui) fn has_address(&self) -> bool {
        self.address.as_ref().is_none_or(SavedAddress::is_set)
    }

    /// The step's form as the daemon's address answers it.
    pub(super) fn address_step(&self) -> AddressStep {
        AddressStep::new(self.address.clone().unwrap_or_default())
    }

    /// The daemon's address as its configuration says it now: links follow
    /// it, and so does the step until the user changes it.
    pub(super) fn install_address(&mut self, address: SavedAddress) {
        // A daemon inside this process serves no page.
        if self.reached_page.is_some() {
            self.page_url = address
                .page_url
                .clone()
                .or_else(|| self.reached_page.clone());
        }
        self.address = Some(address);
        if !self.onboarding.address.touched && self.onboarding.address.focus.is_none() {
            self.onboarding.address = self.address_step();
        }
    }

    /// Asks the daemon about each address the step has.
    pub(super) fn check_addresses(&mut self) {
        for (field, asked) in self.onboarding.address.checks().collect::<Vec<_>>() {
            *self.onboarding.address.check_mut(field) = Some(Check {
                asked: asked.clone(),
                found: None,
            });
            let client = self.client.clone();
            let updates = self.rpc_updates_tx.clone();
            self.spawn_rpc(async move {
                let result = client
                    .check_address(asked.clone())
                    .await
                    .map_err(|error| error.to_string());
                let _ = updates.send(RpcUpdate::AddressChecked {
                    field,
                    asked,
                    result,
                });
            });
        }
    }

    /// One check's answer, unless its address was changed meanwhile.
    pub(super) fn install_address_check(
        &mut self,
        field: AddressField,
        asked: &AddressCheckParams,
        result: Result<AddressCheckResult, String>,
    ) {
        if let Some(check) = self.onboarding.address.check_mut(field)
            && check.asked == *asked
        {
            check.found = Some(match result {
                Ok(result) => rules::check_text(field, asked, &result),
                Err(error) => (false, error),
            });
        }
    }
}
