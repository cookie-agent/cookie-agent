//! Restarting the daemon (`daemon.restart`, client protocol 1.19): the
//! banner while its configuration waits for a restart, the confirmation,
//! and the wait until the connection closes. The views are
//! `crate::views::restart`.

use cookie_agent_client_state::{
    address::SavedAddress,
    restart::{RestartOutcome, restart_banner},
};
use cookie_agent_protocol::{ConfigGetResult, ConfigStatus, RestartWhen, RuntimeChangeReason};
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;

impl Workspace {
    /// Reads the configuration status again, for the banner.
    pub(super) fn refresh_config_status(self) {
        if self.is_guest() {
            return;
        }
        if !self.can_restart.get_untracked() {
            return;
        }
        let Some(client) = self.client() else {
            return;
        };
        let connection = self.connection.get_value();
        let read = self.begin_read(|reads| &mut reads.config_status);
        spawn_local(async move {
            if let Ok(config) = client.get_config().await
                && self.is_current(connection)
                && self.read_is_current(|reads| &mut reads.config_status, read)
            {
                self.note_config(&config);
            }
        });
    }

    /// Notes what `config.get` answered: the status, and the daemon's
    /// address, which the warnings beside links follow.
    pub(super) fn note_config(self, config: &ConfigGetResult) {
        self.note_config_status(&config.status);
        let Some(address) = SavedAddress::applied(config) else {
            return;
        };
        let base = address.share_base().map(str::to_owned);
        if self
            .address
            .with_untracked(|known| known.as_ref() != Some(&address))
        {
            self.address.set(Some(address));
        }
        // Only a change: the links listed then have other addresses.
        if self.share_url.with_untracked(|known| *known != base) {
            self.share_url.set(base);
            self.refresh_shares();
            if self.webhooks.with_untracked(Option::is_some) {
                self.poll_webhooks();
            }
        }
    }

    /// Whether the daemon has an address; yes until that is known, so
    /// nothing asks for one it may have.
    pub fn has_address(self) -> bool {
        self.address
            .with(|address| address.as_ref().is_none_or(SavedAddress::is_set))
    }

    /// Saves the daemon's address and says what changed, or why not.
    pub async fn save_address(self, wanted: SavedAddress) -> Result<Vec<String>, String> {
        let client = self.client().ok_or("Not connected.")?;
        let saved = cookie_agent_client_state::address::save(&client, &wanted).await;
        self.refresh_config_status();
        saved
    }

    /// Notes a status `config.read`, `config.apply`, or `config.reload`
    /// answered.
    pub(super) fn note_config_status(self, status: &ConfigStatus) {
        self.config_status.set(Some(status.clone()));
    }

    /// A runtime change from a configuration change: the status may have
    /// changed with it.
    pub(super) fn config_may_have_changed(self, reasons: &[RuntimeChangeReason]) {
        if reasons.iter().any(|reason| {
            matches!(
                reason,
                RuntimeChangeReason::ConfigReloaded
                    | RuntimeChangeReason::AgentReloaded
                    | RuntimeChangeReason::Resync
            )
        }) {
            self.refresh_config_status();
        }
    }

    /// The banner's text while the configuration waits for a restart.
    pub fn restart_banner(self) -> Option<String> {
        if !self.can_restart.get() {
            return None;
        }
        self.config_status
            .with(|status| status.as_ref().and_then(restart_banner))
    }

    /// Opens the restart confirmation.
    pub fn ask_restart(self) {
        self.restart_confirm.set(true);
    }

    /// Asks the daemon to restart `when` chosen.
    pub fn restart(self, when: RestartWhen) {
        self.restart_confirm.set(false);
        let Some(client) = self.client() else {
            return;
        };
        spawn_local(async move {
            let outcome = RestartOutcome::from_result(when, client.restart_daemon(when).await);
            let status = outcome.status();
            if matches!(outcome, RestartOutcome::Unsupported) && self.installed_update() {
                self.can_restart.set(false);
                self.show_update();
            }
            if matches!(outcome, RestartOutcome::Scheduled { .. }) {
                // Until a notification says more, what the answer said.
                if self.restarting.get_untracked().is_none() {
                    self.restarting.set(Some(status.clone()));
                }
            }
            self.status.set(status);
        });
    }
}
