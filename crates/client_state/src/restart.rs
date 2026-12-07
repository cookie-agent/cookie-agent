//! Restarting the daemon from a client
//! (`docs/site/specs/engine-configuration.md` section 11): the banner while
//! the configuration waits for a restart, the confirmation's two choices,
//! the waiting state, and what `daemon.restart` answered. Every client words
//! them the same way.

use cookie_agent_protocol::{
    ConfigRestartPart, ConfigStatus, DaemonRestartResult, RestartWhen, SessionMeta, SessionStatus,
};
use cookie_agent_protocol_transport::ClientError;

/// The confirmation's default choice.
pub const RESTART_WHEN_IDLE: &str = "Restart when idle";

/// The parts waiting for a restart, as a list: `plugins, runtimes`.
#[must_use]
pub fn restart_parts(status: &ConfigStatus) -> String {
    status
        .restart_required
        .iter()
        .map(|part| match part {
            ConfigRestartPart::Server => "server",
            ConfigRestartPart::Plugins => "plugins",
            ConfigRestartPart::Runtimes => "runtimes",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The banner text while configuration waits for a restart:
/// `Restart needed to apply: plugins, runtimes`; `None` when nothing does.
#[must_use]
pub fn restart_banner(status: &ConfigStatus) -> Option<String> {
    (!status.restart_required.is_empty())
        .then(|| format!("Restart needed to apply: {}", restart_parts(status)))
}

/// How many turns a restart now would interrupt, as far as the client's
/// session list knows: its running sessions.
#[must_use]
pub fn running_turns<'a>(sessions: impl IntoIterator<Item = &'a SessionMeta>) -> usize {
    sessions
        .into_iter()
        .filter(|session| session.status == SessionStatus::Running)
        .count()
}

fn turns(count: usize) -> String {
    if count == 1 {
        "1 running turn".to_owned()
    } else {
        format!("{count} running turns")
    }
}

/// What a waiting restart still waits for: `1 running turn, 2 background
/// calls`; empty when nothing.
#[must_use]
pub fn waiting_for(active_runs: u32, background_calls: u32) -> String {
    let mut parts = Vec::new();
    if active_runs > 0 {
        parts.push(turns(usize::try_from(active_runs).unwrap_or(usize::MAX)));
    }
    match background_calls {
        0 => {}
        1 => parts.push("1 background call".to_owned()),
        count => parts.push(format!("{count} background calls")),
    }
    parts.join(", ")
}

/// The confirmation's other choice: `Restart now (interrupts 2 running
/// turns)`, or `Restart now` when none runs.
#[must_use]
pub fn restart_now_label(running: usize) -> String {
    if running == 0 {
        "Restart now".to_owned()
    } else {
        format!("Restart now (interrupts {})", turns(running))
    }
}

/// What the confirmation explains above its choices.
#[must_use]
pub fn restart_explanation(running: usize) -> String {
    let wait = if running == 0 {
        "When idle waits for any background calls, and any turns sent meanwhile, to \
         finish; now ends them."
            .to_owned()
    } else {
        format!(
            "When idle waits for {} and any background calls, and any turns sent \
             meanwhile, to finish; now interrupts them.",
            turns(running)
        )
    };
    format!(
        "The daemon relaunches itself with the same arguments, applying the configuration \
         that needs a restart and any new cookie binary. {wait} Clients reconnect on their own."
    )
}

/// What `daemon.restart` answered.
#[derive(Debug)]
pub enum RestartOutcome {
    Scheduled {
        when: RestartWhen,
        result: DaemonRestartResult,
    },
    /// `restart_unsupported`: the daemon cannot relaunch itself.
    Unsupported,
    Failed(String),
}

impl RestartOutcome {
    #[must_use]
    pub fn from_result(
        when: RestartWhen,
        result: Result<DaemonRestartResult, ClientError>,
    ) -> Self {
        match result {
            Ok(result) => Self::Scheduled { when, result },
            Err(error) if error.is(&cookie_agent_protocol::errors::RESTART_UNSUPPORTED) => {
                Self::Unsupported
            }
            Err(error) => Self::Failed(error.to_string()),
        }
    }

    /// The status line for it.
    #[must_use]
    pub fn status(&self) -> String {
        match self {
            Self::Scheduled { when, result } => {
                let waiting = waiting_for(result.active_runs, result.background_calls);
                match (when, waiting.is_empty()) {
                    (_, true) => "Restarting…".to_owned(),
                    (RestartWhen::Now, false) => format!("Restarting now, interrupting {waiting}…"),
                    (_, false) => format!("Restarting when idle… ({waiting})"),
                }
            }
            Self::Unsupported => "This daemon can't restart itself; it was not started by \
                                  `cookie daemon`."
                .to_owned(),
            Self::Failed(error) => format!("Restart failed: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::ConfigRevision;

    use super::*;

    fn status(parts: Vec<ConfigRestartPart>) -> ConfigStatus {
        ConfigStatus {
            applied_revision: ConfigRevision::new(format!("sha256:{}", "1".repeat(64)))
                .expect("revision"),
            restart_required: parts,
            error: None,
            diagnostics: Vec::new(),
            native_compaction: Vec::new(),
            deferred_tools: Vec::new(),
        }
    }

    #[test]
    fn the_banner_names_the_parts_waiting_for_a_restart() {
        assert_eq!(restart_banner(&status(Vec::new())), None);
        assert_eq!(
            restart_banner(&status(vec![
                ConfigRestartPart::Plugins,
                ConfigRestartPart::Runtimes
            ]))
            .as_deref(),
            Some("Restart needed to apply: plugins, runtimes")
        );
    }

    #[test]
    fn the_choices_and_the_wait_count_running_turns() {
        assert_eq!(restart_now_label(0), "Restart now");
        assert_eq!(
            restart_now_label(1),
            "Restart now (interrupts 1 running turn)"
        );
        assert_eq!(
            restart_now_label(3),
            "Restart now (interrupts 3 running turns)"
        );
    }

    #[test]
    fn an_unsupported_restart_says_why() {
        let scheduled = RestartOutcome::Scheduled {
            when: RestartWhen::Idle,
            result: DaemonRestartResult {
                scheduled: true,
                active_runs: 1,
                background_calls: 0,
            },
        };
        assert_eq!(scheduled.status(), "Restarting when idle… (1 running turn)");
        let background = RestartOutcome::Scheduled {
            when: RestartWhen::Now,
            result: DaemonRestartResult {
                scheduled: false,
                active_runs: 0,
                background_calls: 2,
            },
        };
        assert_eq!(
            background.status(),
            "Restarting now, interrupting 2 background calls…"
        );
        assert!(
            RestartOutcome::Unsupported
                .status()
                .contains("can't restart")
        );
    }
}
