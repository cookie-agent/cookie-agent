//! The session's commands, as the title bar's ⋮ menu lists them, each a
//! menu entry with a readable name, an icon, and a line saying what it
//! does. A `/` typed into an empty composer lists them too (UX review #25),
//! by their ids, with the model picker; Ctrl+Enter still sends the text as
//! a message. Commands with somewhere else to
//! live are not here: the bottom bar picks the agent, the model, and the
//! permission mode, the composer attaches and stops, the sessions list
//! starts and opens sessions, and the rail opens the daemon-wide views.

use icondata::Icon;

/// A command of the session's ⋮ menu. Each opens a sheet, but Rename
/// edits the title in the title bar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    /// Rename the session, or go back to its automatic title.
    Rename,
    /// Make a link that lets someone else use the session.
    Share,
    /// Copy the session's ID, which other sessions and the CLI reach it by.
    CopyId,
    /// Compact the session's context, with an optional focus.
    Compact,
    /// Set the root session's goal, or pause, resume, or cancel it.
    Goal,
    /// Schedule a prompt into the session: the cron job form, in the
    /// Scheduled prompts view (client protocol 1.15).
    Schedule,
    /// Add a webhook that delivers into the session: the webhook form, in
    /// the Webhooks view (client protocol 1.96.0).
    Webhook,
    /// Search the skills and run one.
    Skills,
    /// The background calls, to stop one.
    Background,
    /// The session's cron jobs (docs/site/specs/session-schedules.md).
    Schedules,
    /// The session's webhooks.
    Webhooks,
    /// The session tree's forwards (client protocol 1.109.0).
    Forwards,
    /// The files of the session's machines (client protocol 1.112.0).
    Files,
    /// The session's runtimes and the daemon's machines.
    Runtime,
    /// The session's permission overrides.
    Permissions,
    /// The session's usage and cost.
    Usage,
    /// Choose which diagnostic rows the transcript shows.
    Events,
    /// The agent preset for new sessions.
    Preset,
}

/// A menu entry: what it runs, its `data-command` id, its name, its icon,
/// and what it does.
pub struct MenuEntry {
    pub command: Command,
    pub id: &'static str,
    pub label: &'static str,
    pub icon: Icon,
    pub description: &'static str,
}

/// The ⋮ menu, in its order: the session's name, what changes the
/// conversation, then what the session runs with, then what it shows.
pub const MENU: &[MenuEntry] = &[
    MenuEntry {
        command: Command::Rename,
        id: "rename",
        label: "Rename",
        icon: icondata::LuPencil,
        description: "Change the session's title, or go back to the automatic one",
    },
    MenuEntry {
        command: Command::Compact,
        id: "compact",
        label: "Compact context",
        icon: icondata::LuMinimize2,
        description: "Summarize the history so far, with an optional focus",
    },
    MenuEntry {
        command: Command::Goal,
        id: "goal",
        label: "Goal",
        icon: icondata::LuTarget,
        description: "Set an objective to work toward; pause, resume, or cancel it",
    },
    MenuEntry {
        command: Command::Share,
        id: "share",
        label: "Share conversation",
        icon: icondata::LuShare2,
        description: "Make a link that lets someone else use this session",
    },
    MenuEntry {
        command: Command::CopyId,
        id: "copy-id",
        label: "Copy session ID",
        icon: icondata::LuCopy,
        description: "Copy the ID other sessions and the CLI reach this session by",
    },
    MenuEntry {
        command: Command::Schedule,
        id: "schedule",
        label: "Schedule a prompt",
        icon: icondata::LuClock,
        description: "Send this session a prompt later, or on a schedule",
    },
    MenuEntry {
        command: Command::Webhook,
        id: "webhook",
        label: "Add a webhook",
        icon: icondata::LuWebhook,
        description: "A URL that turns each request it receives into a message here",
    },
    MenuEntry {
        command: Command::Skills,
        id: "skills",
        label: "Skills",
        icon: icondata::LuWandSparkles,
        description: "Search the skills and run one",
    },
    MenuEntry {
        command: Command::Background,
        id: "background",
        label: "Background calls",
        icon: icondata::LuHourglass,
        description: "The calls running in the background; stop one",
    },
    MenuEntry {
        command: Command::Schedules,
        id: "schedules",
        label: "Schedules",
        icon: icondata::LuAlarmClock,
        description: "The cron jobs that fire into this session, and those made here",
    },
    MenuEntry {
        command: Command::Webhooks,
        id: "webhooks",
        label: "Webhooks",
        icon: icondata::LuWebhook,
        description: "The webhooks that deliver into this session, and those made here",
    },
    MenuEntry {
        command: Command::Forwards,
        id: "forwards",
        label: "Forwards",
        icon: icondata::LuArrowRightLeft,
        description: "The web apps and ports this session's agents forwarded",
    },
    MenuEntry {
        command: Command::Files,
        id: "files",
        label: "Files",
        icon: icondata::LuFolderOpen,
        description: "Browse the files of this session's machines",
    },
    MenuEntry {
        command: Command::Runtime,
        id: "runtime",
        label: "Runtimes",
        icon: icondata::LuServer,
        description: "Attach and detach the session's runtimes",
    },
    MenuEntry {
        command: Command::Permissions,
        id: "permissions",
        label: "Permission rules",
        icon: icondata::LuList,
        description: "The session's own allow, ask, and deny rules",
    },
    MenuEntry {
        command: Command::Usage,
        id: "usage",
        label: "Usage",
        icon: icondata::LuCoins,
        description: "Tokens, cost, and the context size",
    },
    MenuEntry {
        command: Command::Events,
        id: "events",
        label: "Diagnostics",
        icon: icondata::LuListFilter,
        description: "Which diagnostic rows the transcript shows",
    },
    MenuEntry {
        command: Command::Preset,
        id: "preset",
        label: "Agent preset",
        icon: icondata::LuSlidersHorizontal,
        description: "The agents' preset for new sessions",
    },
];

/// What the daemon keeps that some commands need.
#[derive(Clone, Copy, Debug, Default)]
pub struct Keeps {
    /// Cron jobs (client protocol 1.15).
    pub crons: bool,
    /// Webhooks (client protocol 1.96.0).
    pub webhooks: bool,
    /// Forwards (client protocol 1.109.0).
    pub forwards: bool,
    /// A machine's files (client protocol 1.112.0).
    pub files: bool,
}

/// Whether the menu shows `command` to a daemon that keeps `keeps`.
pub const fn offered(command: Command, keeps: Keeps) -> bool {
    match command {
        Command::Schedule | Command::Schedules => keeps.crons,
        Command::Webhook | Command::Webhooks => keeps.webhooks,
        Command::Forwards => keeps.forwards,
        Command::Files => keeps.files,
        _ => true,
    }
}

/// Whether a guest is offered `command`: what acts in the session or only
/// shows it, and not what names it, shares it, or sets it up.
#[must_use]
pub const fn offered_to_guest(command: Command) -> bool {
    !matches!(
        command,
        Command::Rename
            | Command::Share
            | Command::Schedule
            | Command::Schedules
            | Command::Webhook
            | Command::Webhooks
            | Command::Preset
    )
}

/// The menu entry of `command`.
pub fn entry(command: Command) -> &'static MenuEntry {
    MENU.iter()
        .find(|entry| entry.command == command)
        .expect("every command is in the menu")
}

/// What a `/` command of the composer does: a command of the ⋮ menu, or
/// opening the model picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slash {
    Command(Command),
    Model,
}

/// A `/` command as the composer's popover lists it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlashEntry {
    pub slash: Slash,
    /// What follows the `/`.
    pub name: &'static str,
    pub label: &'static str,
    pub icon: Icon,
}

/// The `/` commands the popover leads with, in this order; the menu's
/// others follow in its order.
const SLASH_FIRST: [&str; 4] = ["compact", "goal", "model", "rename"];

/// What the composer's text asks the popover for: the text after a leading
/// `/`, while it is one word; `None` for any other text.
#[must_use]
pub fn slash_query(text: &str) -> Option<&str> {
    let query = text.strip_prefix('/')?;
    (!query.contains(char::is_whitespace)).then_some(query)
}

/// The `/` commands for `query`, those whose name starts with it first,
/// then those whose name or label holds it. `offered` says which of the
/// menu's commands the session offers.
#[must_use]
pub fn slash_entries(query: &str, offered: impl Fn(&MenuEntry) -> bool) -> Vec<SlashEntry> {
    let model = SlashEntry {
        slash: Slash::Model,
        name: "model",
        label: "Pick the model",
        icon: icondata::LuSparkles,
    };
    let mut all: Vec<SlashEntry> = MENU
        .iter()
        .filter(|entry| offered(entry))
        .map(|entry| SlashEntry {
            slash: Slash::Command(entry.command),
            name: entry.id,
            label: entry.label,
            icon: entry.icon,
        })
        .chain([model])
        .collect();
    all.sort_by_key(|entry| {
        SLASH_FIRST
            .iter()
            .position(|first| *first == entry.name)
            .unwrap_or(SLASH_FIRST.len())
    });
    let query = query.to_lowercase();
    let (mut starts, holds): (Vec<_>, Vec<_>) = all
        .into_iter()
        .filter(|entry| {
            entry.name.contains(query.as_str()) || entry.label.to_lowercase().contains(&query)
        })
        .partition(|entry| entry.name.starts_with(query.as_str()));
    starts.extend(holds);
    starts
}

#[cfg(test)]
mod tests {
    use super::{
        Command, Keeps, MENU, Slash, entry, offered, offered_to_guest, slash_entries, slash_query,
    };

    #[test]
    fn a_slash_word_asks_for_commands_and_anything_else_is_a_message() {
        assert_eq!(slash_query("/"), Some(""));
        assert_eq!(slash_query("/co"), Some("co"));
        assert_eq!(slash_query("/compact now"), None);
        assert_eq!(slash_query("/co\n"), None);
        assert_eq!(slash_query("hello /co"), None);
        assert_eq!(slash_query(""), None);
    }

    #[test]
    fn slash_commands_match_by_name_first_and_skip_what_is_not_offered() {
        let names = |query: &str, offered: &dyn Fn(&super::MenuEntry) -> bool| {
            slash_entries(query, offered)
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        };
        let all = |_: &super::MenuEntry| true;
        assert_eq!(names("", &all)[..4], ["compact", "goal", "model", "rename"]);
        assert_eq!(names("", &all).len(), MENU.len() + 1);
        // `co` starts `compact` and `copy-id`, and is in `Share
        // conversation`; `prompt` is in `Schedule a prompt`.
        assert_eq!(names("co", &all), ["compact", "copy-id", "share"]);
        assert_eq!(names("prompt", &all), ["schedule"]);
        assert_eq!(
            slash_entries("mod", all)[0].slash,
            Slash::Model,
            "the model picker is a command too"
        );
        assert!(names("zzz", &all).is_empty());
        let no_rename = |entry: &super::MenuEntry| entry.command != Command::Rename;
        assert!(!names("", &no_rename).contains(&"rename"));
    }

    #[test]
    fn a_guest_acts_and_reads_but_does_not_set_the_session_up() {
        for command in [
            Command::Compact,
            Command::Goal,
            Command::Skills,
            Command::Background,
            Command::Runtime,
            Command::Permissions,
            Command::Usage,
            Command::Events,
        ] {
            assert!(offered_to_guest(command), "{command:?}");
        }
        for command in [
            Command::Rename,
            Command::Share,
            Command::Schedule,
            Command::Webhook,
            Command::Preset,
        ] {
            assert!(!offered_to_guest(command), "{command:?}");
        }
    }

    #[test]
    fn only_a_daemon_that_keeps_cron_jobs_or_webhooks_offers_them() {
        let keeps = |crons, webhooks| Keeps {
            crons,
            webhooks,
            forwards: false,
            files: false,
        };
        assert!(offered(Command::Schedule, keeps(true, false)));
        assert!(!offered(Command::Schedule, keeps(false, true)));
        assert!(offered(Command::Webhook, keeps(false, true)));
        assert!(!offered(Command::Webhook, keeps(true, false)));
        assert!(offered(Command::Goal, keeps(false, false)));
    }

    #[test]
    fn the_menu_lists_every_command_once_by_a_readable_name() {
        for command in [
            Command::Rename,
            Command::Share,
            Command::CopyId,
            Command::Compact,
            Command::Goal,
            Command::Schedule,
            Command::Webhook,
            Command::Schedules,
            Command::Webhooks,
            Command::Skills,
            Command::Background,
            Command::Runtime,
            Command::Permissions,
            Command::Usage,
            Command::Events,
            Command::Preset,
        ] {
            assert_eq!(
                MENU.iter().filter(|entry| entry.command == command).count(),
                1,
                "{command:?}"
            );
            assert_eq!(entry(command).command, command);
        }
        let mut ids = MENU.iter().map(|entry| entry.id).collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), MENU.len(), "ids are distinct");
        for entry in MENU {
            // A name and a sentence, not slash syntax.
            assert!(!entry.label.contains('/'), "{}", entry.label);
            assert!(
                entry.label.starts_with(char::is_uppercase),
                "{}",
                entry.label
            );
            assert!(!entry.description.contains('/'), "{}", entry.description);
            assert!(!entry.description.is_empty());
        }
        assert_eq!(
            MENU.iter()
                .map(|entry| entry.id)
                .take(3)
                .collect::<Vec<_>>(),
            ["rename", "compact", "goal"]
        );
    }
}
