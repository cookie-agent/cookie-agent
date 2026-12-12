//! Copying to the system clipboard.
//!
//! The TUI always writes the OSC 52 escape: the terminal emulator owns that
//! clipboard, so it works over SSH, but the terminal never says whether it
//! took the text, and many (VTE-based ones such as GNOME Terminal, tmux
//! without `set-clipboard`) ignore it. When the TUI runs on the desktop it
//! draws on, it also hands the text to the platform's clipboard command,
//! off the UI thread, and says which of the two it knows reached the
//! clipboard.

use std::ffi::OsString;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A platform clipboard command that reads the text on its standard input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ClipboardTool {
    program: &'static str,
    args: &'static [&'static str],
    /// Windows' `clip` reads UTF-16 with a byte-order mark as Unicode, and
    /// anything else in the console's code page.
    utf16: bool,
}

#[cfg(not(any(target_os = "macos", windows)))]
const WL_COPY: ClipboardTool = ClipboardTool {
    program: "wl-copy",
    args: &[],
    utf16: false,
};
#[cfg(not(any(target_os = "macos", windows)))]
const XCLIP: ClipboardTool = ClipboardTool {
    program: "xclip",
    args: &["-selection", "clipboard"],
    utf16: false,
};
#[cfg(not(any(target_os = "macos", windows)))]
const XSEL: ClipboardTool = ClipboardTool {
    program: "xsel",
    args: &["--clipboard", "--input"],
    utf16: false,
};
#[cfg(target_os = "macos")]
const PBCOPY: ClipboardTool = ClipboardTool {
    program: "pbcopy",
    args: &[],
    utf16: false,
};
#[cfg(windows)]
const CLIP: ClipboardTool = ClipboardTool {
    program: "clip",
    args: &[],
    utf16: true,
};

/// How long a clipboard command may take before the copy gives up on it.
const TOOL_TIMEOUT: Duration = Duration::from_secs(3);

/// The clipboard commands worth trying, in order, given the environment
/// `var` reads. None over SSH: the clipboard there belongs to the remote
/// desktop's session, not the user's, so only OSC 52 reaches them.
pub(super) fn local_clipboard_tools(var: impl Fn(&str) -> Option<OsString>) -> Vec<ClipboardTool> {
    let set = |key: &str| var(key).is_some_and(|value| !value.is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return Vec::new();
    }
    desktop_tools(set)
}

#[cfg(target_os = "macos")]
fn desktop_tools(_set: impl Fn(&str) -> bool) -> Vec<ClipboardTool> {
    vec![PBCOPY]
}

#[cfg(windows)]
fn desktop_tools(_set: impl Fn(&str) -> bool) -> Vec<ClipboardTool> {
    vec![CLIP]
}

/// Wayland's tool first: under XWayland both displays are set, and the
/// Wayland clipboard is the one native windows read.
#[cfg(not(any(target_os = "macos", windows)))]
fn desktop_tools(set: impl Fn(&str) -> bool) -> Vec<ClipboardTool> {
    let mut tools = Vec::new();
    if set("WAYLAND_DISPLAY") {
        tools.push(WL_COPY);
    }
    if set("DISPLAY") {
        tools.extend([XCLIP, XSEL]);
    }
    tools
}

/// What handing the text to the local clipboard came to.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum LocalCopy {
    /// The tool took it.
    Copied,
    /// None of the tools is installed.
    NoTool,
    /// A tool ran and failed.
    Failed(String),
}

/// Hand `text` to the first of `tools` that is installed. Blocks until it
/// exits (the X11 and Wayland tools fork a child that keeps serving the
/// clipboard and exit at once), so callers run it off the UI thread. The
/// tool's output is discarded: a forked server that held our pipe open
/// would keep the wait from ending.
pub(super) fn copy_with_local_tool(text: &str, tools: &[ClipboardTool]) -> LocalCopy {
    for tool in tools {
        let mut child = match Command::new(tool.program)
            .args(tool.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return LocalCopy::Failed(format!("{}: {error}", tool.program)),
        };
        let bytes = if tool.utf16 {
            [0xFF, 0xFE]
                .into_iter()
                .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
                .collect()
        } else {
            text.as_bytes().to_vec()
        };
        // Dropping the pipe at the end of the write is the end of the text.
        let written = match child.stdin.take() {
            Some(mut stdin) => stdin.write_all(&bytes).map_err(|error| error.to_string()),
            None => Err("no input pipe".to_owned()),
        };
        let deadline = Instant::now() + TOOL_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err("timed out".to_owned());
                }
                Err(error) => break Err(error.to_string()),
            }
        };
        return match (written, status) {
            (Err(error), _) | (_, Err(error)) => {
                LocalCopy::Failed(format!("{}: {error}", tool.program))
            }
            (Ok(()), Ok(status)) if status.success() => LocalCopy::Copied,
            (Ok(()), Ok(status)) => {
                LocalCopy::Failed(format!("{} exited with {status}", tool.program))
            }
        };
    }
    LocalCopy::NoTool
}

/// The status after a copy of `characters` characters that only the OSC 52
/// escape carried: the terminal may have dropped it, and its own selection
/// is the way out.
pub(super) fn sent_to_terminal_status(characters: usize) -> String {
    format!(
        "sent {characters} characters to the terminal clipboard (OSC 52) · \
         nothing pasted? Shift+drag selects natively"
    )
}

pub(super) fn copied_status(characters: usize) -> String {
    format!("copied {characters} characters to the clipboard")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
            .collect::<Vec<_>>();
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn over_ssh_no_local_tool_is_tried() {
        for ssh in ["SSH_CONNECTION", "SSH_TTY"] {
            let tools = local_clipboard_tools(env(&[
                (ssh, "x"),
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("DISPLAY", ":0"),
            ]));
            assert!(tools.is_empty(), "{ssh}");
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn the_session_display_picks_the_tools_wayland_first() {
        assert_eq!(
            local_clipboard_tools(env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")])),
            [WL_COPY, XCLIP, XSEL]
        );
        assert_eq!(
            local_clipboard_tools(env(&[("DISPLAY", ":0")])),
            [XCLIP, XSEL]
        );
        // A console without a display has no clipboard to hand text to.
        assert!(local_clipboard_tools(env(&[("DISPLAY", "")])).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_tool_falls_through_and_a_failing_one_says_so() {
        let missing = ClipboardTool {
            program: "cookie-no-such-clipboard-tool",
            args: &[],
            utf16: false,
        };
        assert_eq!(copy_with_local_tool("x", &[missing]), LocalCopy::NoTool);
        let reads = ClipboardTool {
            program: "sh",
            args: &["-c", "cat >/dev/null"],
            utf16: false,
        };
        assert_eq!(
            copy_with_local_tool("x", &[missing, reads]),
            LocalCopy::Copied
        );
        let fails = ClipboardTool {
            program: "sh",
            args: &["-c", "cat >/dev/null; exit 3"],
            utf16: false,
        };
        assert!(matches!(
            copy_with_local_tool("x", &[fails]),
            LocalCopy::Failed(_)
        ));
    }
}
