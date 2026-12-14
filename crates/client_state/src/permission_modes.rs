//! The permission modes every client's mode picker lists, with the names
//! and one-line descriptions of the permissions guide
//! (`docs/site/concepts/permissions.md`).

use cookie_agent_protocol::PermissionMode;

/// A mode as the picker shows it: `label` in plain words, `name` its
/// identifier as configuration and the permissions guide spell it, shown
/// beside the label, and `chip` the label's short form where room is
/// tight (the web's bottom bar).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModeChoice {
    pub mode: PermissionMode,
    pub name: &'static str,
    pub label: &'static str,
    pub chip: &'static str,
    pub description: &'static str,
}

/// Every mode, in the picker's order: the default first.
pub const MODES: [ModeChoice; 5] = [
    ModeChoice {
        mode: PermissionMode::AutoApprove,
        name: "auto-approve",
        label: "Reviewer decides, ask me",
        chip: "Reviewer decides",
        description: "The approval agent decides; what it won't approve comes to you.",
    },
    ModeChoice {
        mode: PermissionMode::AutoApproveN,
        name: "auto-approve-n",
        label: "Reviewer decides, else reject",
        chip: "Reviewer, else reject",
        description: "The approval agent decides; what it would pass to you is rejected.",
    },
    ModeChoice {
        mode: PermissionMode::AutoApproveY,
        name: "auto-approve-y",
        label: "Reviewer decides, else allow",
        chip: "Reviewer, else allow",
        description: "The approval agent decides; what it would pass to you is approved once.",
    },
    ModeChoice {
        mode: PermissionMode::Ask,
        name: "ask",
        label: "Always ask",
        chip: "Always ask",
        description: "Every ask comes to you.",
    },
    ModeChoice {
        mode: PermissionMode::Yolo,
        name: "yolo",
        label: "Allow everything",
        chip: "Allow everything",
        description: "Every ask is approved at once.",
    },
];

/// What holds whatever the mode, under the picker's list.
pub const FOOTNOTE: &str = "Deny rules and the loop guard hold in every mode.";

/// The picker's entry for `mode`.
pub fn choice(mode: PermissionMode) -> ModeChoice {
    MODES
        .into_iter()
        .find(|choice| choice.mode == mode)
        .expect("every mode is listed")
}

/// `mode`'s identifier, as configuration and the TUI's chip spell it.
pub fn mode_name(mode: PermissionMode) -> &'static str {
    choice(mode).name
}

/// `mode` in plain words, as the web's picker names it.
pub fn mode_label(mode: PermissionMode) -> &'static str {
    choice(mode).label
}

/// `mode` in plain words, short, as the web's bottom bar names it.
pub fn mode_chip(mode: PermissionMode) -> &'static str {
    choice(mode).chip
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::PermissionMode;

    use super::{MODES, choice, mode_name};

    #[test]
    fn the_picker_lists_every_mode_once_with_the_default_first() {
        let modes = MODES.map(|choice| choice.mode);
        assert_eq!(
            modes,
            [
                PermissionMode::AutoApprove,
                PermissionMode::AutoApproveN,
                PermissionMode::AutoApproveY,
                PermissionMode::Ask,
                PermissionMode::Yolo,
            ]
        );
        assert_eq!(MODES[0].mode, PermissionMode::default());
        for listed in MODES {
            assert_eq!(choice(listed.mode), listed);
            assert!(listed.description.ends_with('.'), "{}", listed.name);
            assert!(
                !listed.label.is_empty() && !listed.chip.is_empty(),
                "{}",
                listed.name
            );
        }
        assert_eq!(mode_name(PermissionMode::AutoApproveN), "auto-approve-n");
        assert_eq!(mode_name(PermissionMode::Yolo), "yolo");
    }
}
