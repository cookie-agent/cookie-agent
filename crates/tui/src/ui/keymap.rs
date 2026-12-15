//! The TUI's key bindings as data: one table that the `/keys` overlay, the
//! command palette's key hints, and the key reference in
//! `docs/site/clients/tui.md` are all generated from, so none of them can
//! drift from the others.
//!
//! The table describes the bindings; the key handlers in `app/keys.rs`,
//! `app/composer.rs`, `app/pickers.rs`, and `app/approvals.rs` implement
//! them. Change both together.

/// Where a binding applies, which is also the overlay's section.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeySection {
    Composer,
    Transcript,
    Pickers,
    Approvals,
}

impl KeySection {
    pub(crate) const ALL: [Self; 4] = [
        Self::Composer,
        Self::Transcript,
        Self::Pickers,
        Self::Approvals,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Composer => "Composer",
            Self::Transcript => "Transcript",
            Self::Pickers => "Pickers",
            Self::Approvals => "Approvals",
        }
    }
}

/// One binding: the keys as the user presses them, and what they do.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyBinding {
    pub(crate) section: KeySection,
    pub(crate) keys: &'static str,
    pub(crate) action: &'static str,
    /// The palette command (its name without the `/`) that does the same,
    /// whose row shows these keys as its hint.
    pub(crate) command: Option<&'static str>,
}

const fn bind(section: KeySection, keys: &'static str, action: &'static str) -> KeyBinding {
    KeyBinding {
        section,
        keys,
        action,
        command: None,
    }
}

const fn bind_command(
    section: KeySection,
    keys: &'static str,
    action: &'static str,
    command: &'static str,
) -> KeyBinding {
    KeyBinding {
        section,
        keys,
        action,
        command: Some(command),
    }
}

use KeySection::{Approvals, Composer, Pickers, Transcript};

pub(crate) const KEY_BINDINGS: &[KeyBinding] = &[
    bind(Composer, "enter", "send"),
    bind(Composer, "alt+enter", "queue after this turn"),
    bind(Composer, "ctrl+j", "newline"),
    bind_command(Composer, "tab ⇧tab", "next / previous agent", "agent"),
    bind(Composer, "ctrl+t", "model variant"),
    bind(Composer, "↑", "take back the last message"),
    bind(Composer, "ctrl+z", "undo"),
    bind_command(Composer, "f6", "goal", "goal"),
    bind_command(Composer, "esc esc", "stop the run", "cancel"),
    bind(Composer, "ctrl+c", "copy, stop, or quit"),
    bind(Composer, "ctrl+p /", "commands"),
    bind_command(Composer, "?", "keys (empty composer)", "keys"),
    bind_command(
        Transcript,
        "ctrl+o",
        "full / reduced transcript",
        "transcript full",
    ),
    bind_command(
        Transcript,
        "ctrl+o",
        "full / reduced transcript",
        "transcript reduced",
    ),
    bind(Transcript, "pgup pgdn", "scroll"),
    bind(Transcript, "ctrl+end", "back to the bottom"),
    bind(Transcript, "click", "open or fold a row"),
    bind(Transcript, "ctrl+f", "find in the conversation"),
    bind(Transcript, "alt+↑↓", "previous / next session (sidebar)"),
    bind(Transcript, "ctrl+b", "hide / show the session sidebar"),
    bind(Pickers, "enter", "open the highlighted row"),
    bind(Pickers, "↓ tab", "move to the results"),
    bind(Pickers, "ctrl+r", "rename"),
    bind(Pickers, "ctrl+d", "delete"),
    bind(Pickers, "ctrl+k", "mark read / unread"),
    bind(Pickers, "ctrl+t", "pin"),
    bind(Pickers, "ctrl+x", "archive / unarchive"),
    bind(Pickers, "ctrl+g", "archived sessions"),
    bind(Pickers, "ctrl+a", "all directories"),
    bind(Pickers, "ctrl+p", "project filter"),
    bind(Pickers, "ctrl+o", "older sessions"),
    bind(Approvals, "y", "allow once"),
    bind(Approvals, "n", "reject"),
    bind(Approvals, "←→ enter", "choose, confirm"),
    bind(Approvals, "e", "add a note"),
    bind(Approvals, "d", "details"),
    bind(Approvals, "esc", "cancel"),
];

/// The keys that do what the palette command `name` does, for its row's
/// hint.
pub(crate) fn command_keys(name: &str) -> Option<&'static str> {
    KEY_BINDINGS
        .iter()
        .find(|binding| binding.command == Some(name))
        .map(|binding| binding.keys)
}

/// The bindings of `section` whose keys or action contain `query`
/// (case-insensitive), deduplicated by keys and action: one binding can
/// stand for several commands.
pub(crate) fn section_bindings(section: KeySection, query: &str) -> Vec<&'static KeyBinding> {
    let query = query.trim().to_lowercase();
    let mut shown: Vec<&'static KeyBinding> = Vec::new();
    for binding in KEY_BINDINGS
        .iter()
        .filter(|binding| binding.section == section)
    {
        if shown
            .iter()
            .any(|seen| seen.keys == binding.keys && seen.action == binding.action)
        {
            continue;
        }
        if query.is_empty()
            || binding.keys.to_lowercase().contains(&query)
            || binding.action.to_lowercase().contains(&query)
        {
            shown.push(binding);
        }
    }
    shown
}

/// The key reference as Markdown, as `docs/site/clients/tui.md` carries it
/// between its `keys:begin` and `keys:end` markers.
#[cfg(test)]
pub(crate) fn markdown_reference() -> String {
    let mut out = String::new();
    for section in KeySection::ALL {
        out.push_str(&format!(
            "**{}**\n\n| Key | Action |\n|---|---|\n",
            section.title()
        ));
        for binding in section_bindings(section, "") {
            out.push_str(&format!("| `{}` | {} |\n", binding.keys, binding.action));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_hint_names_a_palette_command() {
        for binding in KEY_BINDINGS {
            if let Some(command) = binding.command {
                assert!(
                    crate::ui::slash::COMMANDS
                        .iter()
                        .any(|spec| spec.name == command),
                    "{command}"
                );
            }
        }
    }

    #[test]
    fn the_docs_key_reference_is_generated_from_the_table() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/site/clients/tui.md"
        );
        let docs = std::fs::read_to_string(path).expect("tui docs");
        let begin = "<!-- keys:begin (generated from crates/tui/src/ui/keymap.rs) -->\n";
        let end = "<!-- keys:end -->";
        let start = docs.find(begin).expect("keys:begin marker") + begin.len();
        let stop = docs.find(end).expect("keys:end marker");
        let expected = markdown_reference();
        if std::env::var_os("UPDATE_KEYS_DOC").is_some() {
            let updated = format!("{}{expected}{}", &docs[..start], &docs[stop..]);
            std::fs::write(path, updated).expect("write tui docs");
            return;
        }
        assert_eq!(
            &docs[start..stop],
            expected,
            "the docs' key reference is out of date: run this test with UPDATE_KEYS_DOC=1"
        );
    }

    #[test]
    fn a_filter_matches_keys_or_actions_and_one_binding_shows_once() {
        let transcript = section_bindings(KeySection::Transcript, "");
        assert_eq!(
            transcript
                .iter()
                .filter(|binding| binding.keys == "ctrl+o")
                .count(),
            1
        );
        let found = section_bindings(KeySection::Pickers, "CTRL+R");
        assert_eq!(found.len(), 1);
        assert!(section_bindings(KeySection::Approvals, "ctrl+r").is_empty());
        assert_eq!(command_keys("cancel"), Some("esc esc"));
        assert_eq!(command_keys("transcript reduced"), Some("ctrl+o"));
        assert_eq!(command_keys("sessions"), None);
    }
}
