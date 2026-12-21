//! The daemon's offer, refreshed on connection and on `update.changed`.
use cookie_agent_protocol::UpdateState;
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;

impl Workspace {
    pub(crate) fn read_update(self, install: Option<String>) {
        let Some(client) = self
            .client()
            .filter(|_| self.guest.get_untracked().is_none())
        else {
            return;
        };
        let connection = self.connection.get_value();
        let read = self.begin_read(|reads| &mut reads.update);
        spawn_local(async move {
            let result = match &install {
                Some(tag) => client.install_update(tag.clone()).await,
                None => client.update_status().await,
            };
            if !self.is_current(connection)
                || !self.read_is_current(|reads| &mut reads.update, read)
            {
                return;
            }
            match result {
                Ok(status) => {
                    if status.offer.is_none() {
                        self.update_dialog.set(false);
                    }
                    self.update.set(status);
                    if self.update_dialog.get_untracked() {
                        self.show_update();
                    }
                }
                Err(error) if install.is_some() => {
                    self.update_dialog.set(false);
                    self.status.set(error.to_string());
                    self.read_update(None);
                }
                Err(_) => {} // Older daemon.
            }
        });
    }

    pub(super) fn installed_update(self) -> bool {
        matches!(
            self.update
                .get_untracked()
                .offer
                .as_ref()
                .and_then(|o| o.state.known()),
            Some(UpdateState::Installed)
        )
    }

    pub(crate) fn show_update(self) {
        let restart = self.installed_update() && self.can_restart.get_untracked();
        self.update_dialog.set(!restart);
        if restart {
            self.ask_restart();
        }
    }
}
