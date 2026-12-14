//! What a key does in the composer, as in the TUI: Enter steers, Alt+Enter
//! queues, Shift+Enter, Ctrl+Enter, and Ctrl+J insert a newline, Escape
//! cancels, and Up in an empty composer recalls this client's newest
//! pending or queued message, and Ctrl+Shift+Space starts dictation. On a
//! touch screen's keyboard Enter inserts a newline and the Send button
//! sends. Also
//! which buttons the composer shows, and how tall its text grows.

/// One key press in the composer: the `KeyboardEvent.key` and modifiers.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyPress<'a> {
    pub key: &'a str,
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub meta: bool,
    /// The composer holds no text.
    pub empty: bool,
    /// The press came from a touch screen's on-screen keyboard (the page's
    /// pointer is coarse and cannot hover), whose return key types a
    /// newline: sending is the Send button's.
    pub touch: bool,
}

/// What the composer does with a key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComposerAction {
    /// Submit, steering a running run.
    Steer,
    /// Submit to the queue behind a running run.
    Queue,
    /// Insert a newline.
    Newline,
    /// Cancel the running run.
    Cancel,
    /// Take back this client's newest pending or queued message.
    Recall,
    /// Start dictating (`docs/site/specs/voice-input.md` decision 10).
    Dictate,
    /// The browser handles the key.
    Type,
}

/// How soon after a first Escape a second one stops the run, in ms.
pub const ESCAPE_AGAIN_MS: f64 = 2000.0;

/// The `keyCode` browsers give a key press an input method (IME) takes.
const IME_KEY_CODE: u32 = 229;

/// How long after a composition ends an Enter still belongs to it, in ms:
/// Safari fires the keydown that accepts a candidate just after
/// `compositionend`, with `isComposing` already false.
pub const COMPOSITION_ENTER_GRACE_MS: f64 = 100.0;

/// Whether a key press belongs to an input method (IME) composing Chinese,
/// Japanese, or Korean text, so the composer must leave it alone: Enter
/// then accepts a candidate and Escape dismisses the candidate list. The
/// press is `composing` (`KeyboardEvent.isComposing`) or has `key_code`
/// 229, or it is an Enter `since_composition_end` ms after a composition
/// ended.
pub fn ime_owns(
    key: &str,
    composing: bool,
    key_code: u32,
    since_composition_end: Option<f64>,
) -> bool {
    composing
        || key_code == IME_KEY_CODE
        || (key == "Enter"
            && since_composition_end
                .is_some_and(|since| (0.0..COMPOSITION_ENTER_GRACE_MS).contains(&since)))
}

/// The composer's action for `press`.
pub fn composer_action(press: KeyPress<'_>) -> ComposerAction {
    match press.key {
        "Enter" if press.alt => ComposerAction::Queue,
        "Enter" if press.shift || press.ctrl || press.meta => ComposerAction::Newline,
        "Enter" if press.touch => ComposerAction::Type,
        "Enter" => ComposerAction::Steer,
        "j" | "J" if press.ctrl && !press.alt && !press.meta => ComposerAction::Newline,
        "Escape" => ComposerAction::Cancel,
        " " if press.ctrl && press.shift && !press.alt && !press.meta => ComposerAction::Dictate,
        "ArrowUp" if press.empty && !press.alt && !press.shift && !press.ctrl => {
            ComposerAction::Recall
        }
        _ => ComposerAction::Type,
    }
}

/// The buttons at the composer's bottom right, by whether the session runs
/// (a run or a compaction) and whether there is anything to send.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComposerButtons {
    /// Send (Enter): starts a run; disabled with nothing to send.
    Send { enabled: bool },
    /// Stop (Escape): cancels the run or the compaction.
    Stop,
    /// Steer (Enter) and Queue (Alt+Enter), side by side.
    SteerAndQueue,
    /// Resume (Enter) in place of Send while the session is held
    /// (`docs/site/specs/held-sessions.md`): sends the draft, if any, with
    /// what waits.
    Resume,
}

/// The composer's buttons for a session that is `running`, a draft that
/// `has_input` (text or attached files), and a session that is `held`.
pub const fn composer_buttons(running: bool, has_input: bool, held: bool) -> ComposerButtons {
    match (running, has_input) {
        (false, _) if held => ComposerButtons::Resume,
        (false, has_input) => ComposerButtons::Send { enabled: has_input },
        (true, false) => ComposerButtons::Stop,
        (true, true) => ComposerButtons::SteerAndQueue,
    }
}

/// The most lines the composer grows to before it scrolls.
pub const COMPOSER_MAX_LINES: u32 = 5;

/// The composer's height for text whose content is `content` px tall
/// (`scrollHeight` with the box at its smallest), with lines of `line` px
/// and `padding` px above and below them together: one line at least,
/// [`COMPOSER_MAX_LINES`] at most. The flag says the text scrolls inside.
pub fn composer_height(content: f64, line: f64, padding: f64) -> (f64, bool) {
    let smallest = line + padding;
    let largest = line * f64::from(COMPOSER_MAX_LINES) + padding;
    (content.clamp(smallest, largest), content > largest + 0.5)
}

#[cfg(test)]
mod tests {
    use super::{
        COMPOSER_MAX_LINES, COMPOSITION_ENTER_GRACE_MS, ComposerAction, ComposerButtons, KeyPress,
        composer_action, composer_buttons, composer_height, ime_owns,
    };

    #[test]
    fn an_input_method_keeps_its_keys() {
        // Composing, by either signal: Enter and Escape are the IME's.
        for key in ["Enter", "Escape"] {
            assert!(ime_owns(key, true, 13, None));
            assert!(ime_owns(key, false, 229, None));
        }
        // Safari's accepting Enter, just after the composition ended.
        assert!(ime_owns("Enter", false, 13, Some(0.0)));
        assert!(ime_owns(
            "Enter",
            false,
            13,
            Some(COMPOSITION_ENTER_GRACE_MS - 1.0)
        ));
        // A later Enter sends, and Escape after a composition is the page's.
        assert!(!ime_owns(
            "Enter",
            false,
            13,
            Some(COMPOSITION_ENTER_GRACE_MS)
        ));
        assert!(!ime_owns("Escape", false, 27, Some(0.0)));
        assert!(!ime_owns("Enter", false, 13, None));
    }

    #[test]
    fn the_buttons_follow_the_run_and_the_draft() {
        assert_eq!(
            composer_buttons(false, false, false),
            ComposerButtons::Send { enabled: false }
        );
        assert_eq!(
            composer_buttons(false, true, false),
            ComposerButtons::Send { enabled: true }
        );
        assert_eq!(composer_buttons(true, false, false), ComposerButtons::Stop);
        assert_eq!(
            composer_buttons(true, true, false),
            ComposerButtons::SteerAndQueue
        );
        // A held session resumes, with a draft or without; a running one
        // still stops.
        assert_eq!(
            composer_buttons(false, false, true),
            ComposerButtons::Resume
        );
        assert_eq!(composer_buttons(false, true, true), ComposerButtons::Resume);
        assert_eq!(composer_buttons(true, false, true), ComposerButtons::Stop);
    }

    #[test]
    fn the_composer_grows_from_one_line_to_five_then_scrolls() {
        let (line, padding) = (20.0, 24.0);
        assert_eq!(composer_height(0.0, line, padding), (44.0, false));
        assert_eq!(composer_height(44.0, line, padding), (44.0, false));
        assert_eq!(composer_height(84.0, line, padding), (84.0, false));
        let five = line * f64::from(COMPOSER_MAX_LINES) + padding;
        assert_eq!(composer_height(five, line, padding), (five, false));
        assert_eq!(composer_height(five + 20.0, line, padding), (five, true));
    }

    fn press(key: &str) -> KeyPress<'_> {
        KeyPress {
            key,
            ..KeyPress::default()
        }
    }

    #[test]
    fn ctrl_shift_space_dictates() {
        let space = KeyPress {
            ctrl: true,
            shift: true,
            ..press(" ")
        };
        assert_eq!(composer_action(space), ComposerAction::Dictate);
        for other in [
            press(" "),
            KeyPress {
                ctrl: true,
                ..press(" ")
            },
            KeyPress {
                shift: true,
                ..press(" ")
            },
            KeyPress { alt: true, ..space },
        ] {
            assert_eq!(composer_action(other), ComposerAction::Type);
        }
    }

    #[test]
    fn keys_map_as_in_the_tui() {
        assert_eq!(composer_action(press("Enter")), ComposerAction::Steer);
        assert_eq!(
            composer_action(KeyPress {
                alt: true,
                ..press("Enter")
            }),
            ComposerAction::Queue
        );
        for newline in [
            KeyPress {
                shift: true,
                ..press("Enter")
            },
            KeyPress {
                ctrl: true,
                ..press("Enter")
            },
            KeyPress {
                ctrl: true,
                ..press("j")
            },
        ] {
            assert_eq!(composer_action(newline), ComposerAction::Newline);
        }
        assert_eq!(composer_action(press("Escape")), ComposerAction::Cancel);
        // A touch screen's return key types its newline; Alt+Enter still
        // queues from a keyboard attached to it.
        let touch = |key| KeyPress {
            touch: true,
            ..press(key)
        };
        assert_eq!(composer_action(touch("Enter")), ComposerAction::Type);
        assert_eq!(
            composer_action(KeyPress {
                alt: true,
                ..touch("Enter")
            }),
            ComposerAction::Queue
        );
        assert_eq!(
            composer_action(KeyPress {
                empty: true,
                ..press("ArrowUp")
            }),
            ComposerAction::Recall
        );
        // Up in a draft moves the caret.
        assert_eq!(composer_action(press("ArrowUp")), ComposerAction::Type);
        assert_eq!(composer_action(press("j")), ComposerAction::Type);
        assert_eq!(composer_action(press("a")), ComposerAction::Type);
    }
}
