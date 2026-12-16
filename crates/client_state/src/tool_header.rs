//! How a tool call's header reads in every client: the icon of its hint
//! and the primary argument shown after its title; and which argument
//! blocks an expanded call shows under it, leaving out what the header
//! already says.

use cookie_agent_protocol::{DisplayBlock, Open, ToolHint, ToolPresentation};

use crate::ToolCallState;

/// What a call's result comes to, for its header: see
/// [`ToolCallState::result_summary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResultSummary {
    /// The exit code of the last command the result shows.
    pub exit_code: Option<i32>,
    /// Lines the call's changes added and removed.
    pub added: u64,
    pub removed: u64,
}

impl ResultSummary {
    /// The summary of a result's display blocks.
    pub fn of(display: &[Open<DisplayBlock>]) -> Self {
        let mut summary = Self::default();
        for block in display.iter().filter_map(Open::known) {
            match block {
                DisplayBlock::Terminal { exit_code, .. } => {
                    if exit_code.is_some() {
                        summary.exit_code = *exit_code;
                    }
                }
                DisplayBlock::Diff(diff) => {
                    summary.added += diff.added;
                    summary.removed += diff.removed;
                }
                _ => {}
            }
        }
        summary
    }

    /// Whether the result says the call went wrong: a command exited
    /// non-zero.
    pub fn failed(self) -> bool {
        self.exit_code.is_some_and(|code| code != 0)
    }
}

/// The icon for a tool hint (spec 12.2). Hints are open labels: one this
/// build does not document, or none, gets the generic icon. The tool's name
/// is never consulted.
pub fn hint_icon(hint: Option<&str>) -> &'static str {
    match hint.unwrap_or(ToolHint::GENERIC) {
        ToolHint::SHELL => "💻",
        ToolHint::FILE_READ => "📖",
        ToolHint::FILE_WRITE | ToolHint::FILE_EDIT => "📝",
        ToolHint::FETCH => "🌐",
        ToolHint::SEARCH => "🔍",
        ToolHint::DELEGATE => "🤖",
        ToolHint::MESSAGE => "📨",
        ToolHint::SKILL => "✨",
        ToolHint::GOAL => "🎯",
        ToolHint::FIGURE => "🎨",
        _ => "🔨",
    }
}

/// Flatten an on-wire primary argument for single-line header display. The
/// wire type is byte-capped only, so control characters reach the client:
/// map each to a space before collapsing whitespace runs.
pub fn flatten_header_argument(argument: &str) -> String {
    argument
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The schemes a memory URL starts with, one per memory layer.
const MEMORY_SCHEMES: [&str; 4] = ["user://", "agent://", "machine://", "project://"];

/// Whether `text` is a memory URL, such as `project://cookie-agent/release`:
/// a layer's scheme, then a name, and no whitespace. A client opens one in
/// its Memory view, from a call's header or from a display `link` block.
pub fn is_memory_url(text: &str) -> bool {
    MEMORY_SCHEMES.iter().any(|scheme| {
        text.strip_prefix(scheme)
            .is_some_and(|rest| !rest.is_empty() && !rest.contains(char::is_whitespace))
    })
}

/// The byte range of the first memory URL in `text`, a header as a client
/// drew it: a word that starts with a layer's scheme, up to the next
/// whitespace. A URL the header cut short ends at its `…`, which the range
/// covers.
pub fn memory_url_span(text: &str) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let trimmed = word.trim_end_matches(char::is_whitespace);
        if MEMORY_SCHEMES
            .iter()
            .any(|scheme| trimmed.len() > scheme.len() && trimmed.starts_with(scheme))
        {
            return Some(start..start + trimmed.len());
        }
        start += word.len();
    }
    None
}

/// Characters of an argument a title must show before its `…` for the
/// title to count as naming the argument it cut short.
const MIN_CUT_ARGUMENT_CHARS: usize = 8;

/// Whether `title` already shows `argument`, whole or cut short before a
/// `…`, so the header does not repeat it.
fn title_names_argument(title: &str, argument: &str) -> bool {
    if argument.is_empty() || title.contains(argument) {
        return true;
    }
    // A path the title names by its trailing parts, as an agent's
    // `Read src/main.rs` names `/work/src/main.rs`.
    if !argument.contains(char::is_whitespace)
        && argument
            .match_indices('/')
            .map(|(slash, _)| &argument[slash + 1..])
            .any(|tail| !tail.is_empty() && title_has_path(title, tail))
    {
        return true;
    }
    // A title cut at its byte bound without a mark, as older runtimes cut
    // `Run `…: what follows its first quote is the start of the argument,
    // with no closing quote (the argument may hold quotes of its own).
    if let Some((_, open)) = title.split_once('`')
        && open.chars().count() >= MIN_CUT_ARGUMENT_CHARS
        && argument.starts_with(open.trim_end())
    {
        return true;
    }
    title.match_indices('…').any(|(end, _)| {
        let shown = &title[..end];
        shown.char_indices().any(|(start, _)| {
            let prefix = &shown[start..];
            prefix.chars().count() >= MIN_CUT_ARGUMENT_CHARS && argument.starts_with(prefix)
        })
    })
}

/// Whether `title` holds `path` as a whole path: not inside a longer word
/// or path (`a.rs` is not named by `data.rs`).
fn title_has_path(title: &str, path: &str) -> bool {
    title.match_indices(path).any(|(start, _)| {
        let before = title[..start].chars().next_back();
        let after = title[start + path.len()..].chars().next();
        before.is_none_or(|character| character.is_whitespace() || "`'\"(".contains(character))
            && after
                .is_none_or(|character| character.is_whitespace() || "`'\"):,".contains(character))
    })
}

/// The texts a header already shows of a call: its primary argument, and
/// what its title quotes between backticks, each trimmed.
fn header_texts(presentation: &ToolPresentation) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(argument) = &presentation.primary_argument {
        texts.push(argument.as_str().trim().to_owned());
    }
    let title = presentation.title.as_str();
    let mut quoted = title.split('`').skip(1).step_by(2);
    // Only a closed quote counts: `split` yields an unclosed one too.
    if title.matches('`').count() >= 2 {
        texts.extend(quoted.by_ref().map(|text| text.trim().to_owned()));
    }
    texts.retain(|text| !text.is_empty());
    texts
}

/// The argument blocks an expanded call shows: a block whose text is what
/// the header already shows (the primary argument, or the text its title
/// quotes) is left out, and so is a key/value entry whose value is the
/// primary argument, and a key/value block left with no entries. A block
/// that differs, such as a long command the header shortened, stays. The
/// decision reads the presentation only, never the tool's name.
pub fn shown_arguments(presentation: &ToolPresentation) -> Vec<Open<DisplayBlock>> {
    let primary = presentation
        .primary_argument
        .as_ref()
        .map(|argument| argument.as_str());
    let shown = header_texts(presentation);
    let repeats = |text: &str| {
        let text = text.trim();
        shown.iter().any(|shown| shown == text)
    };
    presentation
        .arguments
        .iter()
        .filter_map(|block| match block {
            Open::Known(
                DisplayBlock::Text { text, .. }
                | DisplayBlock::Code { text, .. }
                | DisplayBlock::Markdown { text, .. },
            ) if repeats(text) => None,
            Open::Known(DisplayBlock::KeyValue { entries, .. }) if primary.is_some() => {
                let kept = entries
                    .iter()
                    .filter(|entry| Some(entry.value.as_str()) != primary)
                    .cloned()
                    .collect::<Vec<_>>();
                if kept.is_empty() {
                    return None;
                }
                let mut block = block.clone();
                if let Open::Known(DisplayBlock::KeyValue { entries, .. }) = &mut block {
                    *entries = kept;
                }
                Some(block)
            }
            _ => Some(block.clone()),
        })
        .collect()
}

/// What a call's header row shows once the noise is taken out (UX review
/// 2026-12-12, #41): the title without a leading `cd DIR && ` (or `;`) in
/// its quoted command, which moves to [`Self::directory`]; paths under the
/// session's workspace shown relative to it; an argument that only repeats
/// what the title names left out; and, for a call with no primary
/// argument, the search query its arguments hold.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QuietHeader {
    pub title: String,
    /// The title with its `cd` kept (paths still relative), for a row with
    /// no room to show [`Self::directory`] apart.
    pub full_title: String,
    pub argument: Option<String>,
    /// The directory the command changes into first, relative to the
    /// workspace; `None` when there is none or it is the workspace.
    pub directory: Option<String>,
}

/// The keys of a key/value argument that hold a search's query, which a
/// header shows when the call names no primary argument.
const QUERY_KEYS: [&str; 4] = ["query", "q", "search_query", "search"];

/// `text` with every path under `workspace` written relative to it.
pub fn relative_paths(text: &str, workspace: Option<&str>) -> String {
    let Some(workspace) = workspace
        .map(|workspace| workspace.trim_end_matches(['/', '\\']))
        .filter(|workspace| workspace.len() > 1)
    else {
        return text.to_owned();
    };
    text.replace(&format!("{workspace}/"), "")
}

/// A title whose first quoted command starts with `cd DIR && ` or
/// `cd DIR; `: the title without it, and `DIR`. `None` when the command is
/// nothing but the `cd`.
pub fn split_cd_prefix(title: &str) -> Option<(String, String)> {
    let quote = title.find('`')?;
    let command = title[quote + 1..].strip_prefix("cd ")?;
    let command = command.trim_start();
    let (directory, rest) = match command.chars().next()? {
        delimiter @ ('"' | '\'') => {
            let end = command[1..].find(delimiter)? + 1;
            (&command[1..end], &command[end + 1..])
        }
        _ => {
            let end = command
                .find(|character: char| character.is_whitespace() || matches!(character, ';' | '&'))
                .unwrap_or(command.len());
            (&command[..end], &command[end..])
        }
    };
    let rest = rest.trim_start();
    let rest = rest
        .strip_prefix("&&")
        .or_else(|| rest.strip_prefix(';'))?
        .trim_start();
    if directory.is_empty() || rest.is_empty() || rest.starts_with('`') {
        return None;
    }
    Some((format!("{}{rest}", &title[..=quote]), directory.to_owned()))
}

impl ToolCallState {
    /// The header with the noise taken out ([`QuietHeader`]), for a call of
    /// a session working in `workspace`.
    pub fn quiet_header(&self, workspace: Option<&str>) -> QuietHeader {
        let title = flatten_header_argument(self.presentation.title.as_str());
        let full_title = relative_paths(&title, workspace);
        let (title, directory) = match split_cd_prefix(&title) {
            Some((title, directory)) => (title, Some(directory)),
            None => (title, None),
        };
        let title = relative_paths(&title, workspace);
        let directory = directory
            .map(|directory| relative_paths(&directory, workspace))
            .filter(|directory| {
                let workspace = workspace.map(|workspace| workspace.trim_end_matches('/'));
                !matches!(directory.as_str(), "." | "./") && Some(directory.as_str()) != workspace
            });
        let argument = self
            .header_argument()
            .map(|argument| relative_paths(&argument, workspace))
            .and_then(|argument| {
                if title.contains(argument.as_str()) {
                    return None;
                }
                // `Read artifact job_1/stderr` with `job_1/stderr [offset=-16]`
                // names the artifact once.
                match argument.split_once(' ') {
                    Some((head, rest)) if title_has_path(&title, head) => {
                        Some(rest.trim().to_owned()).filter(|rest| !rest.is_empty())
                    }
                    _ => Some(argument),
                }
            })
            .or_else(|| {
                if self.presentation.primary_argument.is_some() {
                    return None;
                }
                self.presentation
                    .arguments
                    .iter()
                    .find_map(|block| match block {
                        Open::Known(DisplayBlock::KeyValue { entries, .. }) => entries
                            .iter()
                            .find(|entry| QUERY_KEYS.contains(&entry.key.as_str()))
                            .map(|entry| format!("“{}”", flatten_header_argument(&entry.value))),
                        _ => None,
                    })
            });
        QuietHeader {
            title,
            full_title,
            argument,
            directory,
        }
    }

    /// The argument blocks its expanded body shows ([`shown_arguments`]).
    pub fn shown_arguments(&self) -> Vec<Open<DisplayBlock>> {
        shown_arguments(&self.presentation)
    }

    /// The primary argument as the header shows it after the title,
    /// flattened to one line; `None` when there is none or the title
    /// already names it.
    pub fn header_argument(&self) -> Option<String> {
        let argument =
            flatten_header_argument(self.presentation.primary_argument.as_ref()?.as_str());
        let title = flatten_header_argument(self.presentation.title.as_str());
        argument_after_title(&title, argument)
    }

    /// The memory URL the call names as its primary argument, which its
    /// header links to the Memory view; `None` for any other call. The
    /// decision reads the argument only, never the tool's name.
    pub fn memory_url(&self) -> Option<&str> {
        let argument = self.presentation.primary_argument.as_ref()?.as_str().trim();
        is_memory_url(argument).then_some(argument)
    }

    /// The file a call reads, writes, or edits, as its primary argument
    /// names it, which clients link to the file in their file browsers
    /// (`docs/site/specs/file-browsing.md` section 7.3): only for a call
    /// whose hint says it works on a file, and one line.
    pub fn file_path(&self) -> Option<&str> {
        let hint = self.presentation.hint.as_ref()?;
        if !matches!(
            hint.rendered(),
            cookie_agent_protocol::ToolHint::FILE_READ
                | cookie_agent_protocol::ToolHint::FILE_WRITE
                | cookie_agent_protocol::ToolHint::FILE_EDIT
        ) {
            return None;
        }
        let argument = self.presentation.primary_argument.as_ref()?.as_str().trim();
        (!argument.is_empty() && !argument.contains('\n') && !is_memory_url(argument))
            .then_some(argument)
    }

    /// The progress a running call shows, unless its header already says
    /// it (an ACP agent's progress repeats the command its title runs).
    pub fn shown_progress(&self) -> Option<&str> {
        let progress = self
            .progress
            .as_deref()
            .filter(|_| self.status == crate::ToolStatus::Running)?;
        let flat = flatten_header_argument(progress);
        (!title_names_argument(&self.header_text(), &flat)).then_some(progress)
    }

    /// The header's title alone, as [`header_text`](Self::header_text)
    /// starts with it.
    pub fn header_title(&self) -> String {
        flatten_header_argument(self.presentation.title.as_str())
    }

    /// What the call's result comes to, for its header's end
    /// (`docs/site/specs/web-polish.md`, P3): the last command's exit code,
    /// and the lines its changes added and removed.
    pub fn result_summary(&self) -> ResultSummary {
        ResultSummary::of(&self.display)
    }

    /// Whether an expanded call's argument blocks hold everything its
    /// header shows of its arguments, as a shell call's code block holds
    /// the command its title quotes: the expanded header then stays one
    /// line, cut to fit, rather than wrapping what the block shows in full.
    /// The decision reads the presentation only, never the tool's name.
    pub fn header_shown_below(&self) -> bool {
        let blocks = shown_arguments(&self.presentation)
            .iter()
            .filter_map(|block| match block {
                Open::Known(
                    DisplayBlock::Text { text, .. }
                    | DisplayBlock::Code { text, .. }
                    | DisplayBlock::Markdown { text, .. },
                ) => Some(flatten_header_argument(text)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let texts = header_texts(&self.presentation);
        !blocks.is_empty()
            && !texts.is_empty()
            && texts.iter().all(|text| {
                let text = flatten_header_argument(text);
                let shown = text.trim_end_matches('…').trim_end();
                blocks.iter().any(|block| block.contains(shown))
            })
    }

    /// The header's text: the title, then the argument it does not name.
    pub fn header_text(&self) -> String {
        let title = flatten_header_argument(self.presentation.title.as_str());
        match self.header_argument() {
            Some(argument) => format!("{title} {argument}"),
            None => title,
        }
    }
}

/// What of `argument` a header shows after `title`: none when the title
/// names it, and only the rest when the title ends with what the argument
/// starts with (`Read artifact job_1a2b`, then `job_1a2b · last 15 lines`).
fn argument_after_title(title: &str, argument: String) -> Option<String> {
    if title_names_argument(title, &argument) {
        return None;
    }
    if let Some((_, last)) = title.rsplit_once(' ')
        && let Some(rest) = argument.strip_prefix(last)
        && rest.starts_with(' ')
        && !rest.trim().is_empty()
    {
        return Some(rest.trim_start().to_owned());
    }
    Some(argument)
}

#[cfg(test)]
mod quiet_header_tests {
    use super::split_cd_prefix;

    #[test]
    fn a_leading_cd_moves_out_of_the_title() {
        assert_eq!(
            split_cd_prefix("Run `cd cookie-agent; cargo fmt --all`"),
            Some((
                "Run `cargo fmt --all`".to_owned(),
                "cookie-agent".to_owned()
            ))
        );
        assert_eq!(
            split_cd_prefix("Run `cd \"my dir\" && ls -la`"),
            Some(("Run `ls -la`".to_owned(), "my dir".to_owned()))
        );
        assert_eq!(
            split_cd_prefix("Run `cd /tmp/x&&make`"),
            Some(("Run `make`".to_owned(), "/tmp/x".to_owned()))
        );
        // Nothing after the `cd`, or no `cd` first: unchanged.
        assert_eq!(split_cd_prefix("Run `cd /tmp/x`"), None);
        assert_eq!(split_cd_prefix("Run `ls; cd x && y`"), None);
        assert_eq!(split_cd_prefix("Run `cd x | y`"), None);
        assert_eq!(split_cd_prefix("Read file"), None);
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        BoundedDisplayText, DisplayBlock, KeyValueEntry, Open, PreparedPresentation,
        SafeDisplayText, ToolIdentity, ToolPresentation,
    };

    use super::{
        argument_after_title, flatten_header_argument, hint_icon, is_memory_url, memory_url_span,
        shown_arguments, title_names_argument,
    };

    fn presentation(
        title: &str,
        primary: Option<&str>,
        arguments: Vec<DisplayBlock>,
    ) -> ToolPresentation {
        let prepared = PreparedPresentation::new(
            SafeDisplayText::new(title).expect("title"),
            primary.map(|primary| BoundedDisplayText::new(primary).expect("argument")),
        )
        .with_hint("shell")
        .with_arguments(arguments);
        ToolPresentation::new(
            prepared,
            ToolIdentity {
                name: "x".into(),
                published_name: "x".into(),
                source: None,
            },
        )
    }

    fn call(presentation: ToolPresentation) -> crate::ToolCallState {
        crate::ToolCallState::started(
            cookie_agent_protocol::ToolCallId::new_v7(),
            crate::AssistantToolCallRef {
                model_turn_seq: 1,
                content_index: 0,
                model_call_id: cookie_agent_protocol::ModelCallId::new("call").unwrap(),
                provider_item_id: None,
            },
            presentation,
            "{}".into(),
        )
    }

    #[test]
    fn a_quiet_header_moves_the_cd_out_and_shows_workspace_paths_relative() {
        let quiet = call(presentation(
            "Run `cd /work/repo/sub && cat /work/repo/src/main.rs`",
            None,
            Vec::new(),
        ))
        .quiet_header(Some("/work/repo"));
        assert_eq!(quiet.title, "Run `cat src/main.rs`");
        assert_eq!(quiet.directory.as_deref(), Some("sub"));
        assert_eq!(quiet.full_title, "Run `cd sub && cat src/main.rs`");
        // Changing into the workspace itself says nothing.
        let quiet = call(presentation("Run `cd /work/repo; ls`", None, Vec::new()))
            .quiet_header(Some("/work/repo/"));
        assert_eq!(quiet.directory, None);
        assert_eq!(quiet.title, "Run `ls`");
        // Outside the workspace a path stays whole.
        let quiet = call(presentation("Read", Some("/tmp/x/shot.png"), Vec::new()))
            .quiet_header(Some("/work/repo"));
        assert_eq!(quiet.argument.as_deref(), Some("/tmp/x/shot.png"));
        let quiet = call(presentation(
            "Read",
            Some("/work/repo/shots/a.png"),
            Vec::new(),
        ))
        .quiet_header(Some("/work/repo"));
        assert_eq!(quiet.argument.as_deref(), Some("shots/a.png"));
    }

    #[test]
    fn a_quiet_header_names_an_artifact_once_and_shows_a_search_query() {
        let quiet = call(presentation(
            "Read artifact job_1/stderr",
            Some("job_1/stderr [offset=-16]"),
            Vec::new(),
        ))
        .quiet_header(None);
        assert_eq!(quiet.argument.as_deref(), Some("[offset=-16]"));
        let quiet = call(presentation(
            "exa_web_search_exa",
            None,
            vec![DisplayBlock::KeyValue {
                entries: vec![
                    KeyValueEntry {
                        key: "numResults".into(),
                        value: "5".into(),
                    },
                    KeyValueEntry {
                        key: "query".into(),
                        value: "codex-acp steering".into(),
                    },
                ],
                omitted_entries: None,
            }],
        ))
        .quiet_header(None);
        assert_eq!(quiet.argument.as_deref(), Some("“codex-acp steering”"));
    }

    fn code(text: &str) -> DisplayBlock {
        DisplayBlock::Code {
            text: text.into(),
            language: Some("bash".into()),
            start_line: None,
            omitted_lines: None,
        }
    }

    #[test]
    fn a_header_leaves_out_the_start_of_an_argument_its_title_ends_with() {
        let after = |title: &str, argument: &str| argument_after_title(title, argument.into());
        assert_eq!(
            after("Read artifact job_1a2b", "job_1a2b · last 15 lines").as_deref(),
            Some("· last 15 lines")
        );
        assert_eq!(after("Read artifact job_1a2b", "job_1a2b"), None);
        assert_eq!(after("Run", "Run it").as_deref(), Some("Run it"));
        assert_eq!(
            after("Read file", "src/lib.rs").as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            after("Read artifact job_1", "job_12 x").as_deref(),
            Some("job_12 x")
        );
    }

    #[test]
    fn a_block_the_header_already_shows_is_left_out() {
        // The title quotes it.
        let quoted = presentation(
            "Run `python3 test_greet.py`",
            None,
            vec![code(" python3 test_greet.py\n")],
        );
        assert!(shown_arguments(&quoted).is_empty());
        // The primary argument is it.
        let primary = presentation(
            "Run a command",
            Some("cargo test"),
            vec![code("cargo test")],
        );
        assert!(shown_arguments(&primary).is_empty());
        // A key/value entry of the primary argument, beside one kept.
        let entries = presentation(
            "Fetch a page",
            Some("https://example.com"),
            vec![DisplayBlock::KeyValue {
                entries: vec![
                    KeyValueEntry {
                        key: "url".into(),
                        value: "https://example.com".into(),
                    },
                    KeyValueEntry {
                        key: "format".into(),
                        value: "markdown".into(),
                    },
                ],
                omitted_entries: None,
            }],
        );
        let shown = shown_arguments(&entries);
        let [Open::Known(DisplayBlock::KeyValue { entries, .. })] = shown.as_slice() else {
            panic!("one key/value block: {shown:?}")
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "format");
    }

    #[test]
    fn a_block_that_says_more_than_the_header_stays() {
        // The header shortened a long command: the block has all of it.
        let long = "for f in *.rs; do\n  rustfmt --check \"$f\"\ndone";
        let shortened = presentation("Run `for f in *.rs; do…`", None, vec![code(long)]);
        assert_eq!(shown_arguments(&shortened).len(), 1);
        let other = presentation("Run `ls`", Some("ls"), vec![code("ls -la")]);
        assert_eq!(shown_arguments(&other).len(), 1);
        // An unclosed backtick quotes nothing.
        let unclosed = presentation("Run `ls", None, vec![code("ls")]);
        assert_eq!(shown_arguments(&unclosed).len(), 1);
    }

    #[test]
    fn an_open_header_stays_one_line_when_a_block_below_shows_it_whole() {
        let command = "cd repo\npython - <<'PY'\nimport json, time\nprint(json.dumps({}))\nPY";
        let line = flatten_header_argument(command);
        // A title cut with a mark, over the whole command in a code block.
        let cut = call(presentation(
            &format!("Run `{}…`", &line[..20]),
            Some(&line),
            vec![DisplayBlock::code(command, Some("sh".into()))],
        ));
        assert!(cut.header_shown_below());
        // A multi-line command the title quotes whole: the block shows it too.
        let whole = call(presentation(
            &format!("Run `{line}`"),
            Some(&line),
            vec![DisplayBlock::code(command, Some("sh".into()))],
        ));
        assert!(whole.header_shown_below());
        // A one-line command: its block repeats the header, so it is left
        // out, and the header is all there is.
        let short = call(presentation(
            "Run `ls -la`",
            Some("ls -la"),
            vec![DisplayBlock::code("ls -la", Some("sh".into()))],
        ));
        assert!(!short.header_shown_below());
        // A path the blocks below do not show.
        let read = call(presentation(
            "Read",
            Some("/work/a/very/long/path/main.rs"),
            vec![DisplayBlock::KeyValue {
                entries: vec![KeyValueEntry {
                    key: "offset".into(),
                    value: "10".into(),
                }],
                omitted_entries: None,
            }],
        ));
        assert!(!read.header_shown_below());
    }

    #[test]
    fn a_title_that_names_its_argument_is_not_repeated() {
        assert!(title_names_argument("Run `sleep 8`", "sleep 8"));
        assert!(title_names_argument(
            "Run `printf 'a long…`",
            "printf 'a long command'"
        ));
        assert!(!title_names_argument("Run a command", "sleep 8"));
        assert!(!title_names_argument("Run `pr…`", "printf 'x'"));
        // A title cut at its byte bound with no mark.
        assert!(title_names_argument(
            "Run `cd repo; python - <<'PY' import json",
            "cd repo; python - <<'PY' import json, time"
        ));
        assert!(!title_names_argument(
            "Run `cd repo; make",
            "ls -la; make all"
        ));
        assert!(title_names_argument(
            "Run `echo `date`; python - <<'PY' print(1)",
            "echo `date`; python - <<'PY' print(1); print(2)"
        ));
        // A whole quote is not a cut one.
        assert!(!title_names_argument("Run `make all`", "make all -j8"));
        // A path the title names by its trailing parts.
        assert!(title_names_argument(
            "Read src/main.rs (10 - 20)",
            "/work/app/src/main.rs"
        ));
        assert!(title_names_argument(
            "Edit main.rs",
            "/work/app/src/main.rs"
        ));
        assert!(!title_names_argument("Edit data.rs", "/work/a.rs"));
        assert!(!title_names_argument(
            "Read other/main.rs",
            "/work/src/main.rs"
        ));
        assert_eq!(flatten_header_argument("a\n\tb  c"), "a b c");
    }

    #[test]
    fn icons_follow_the_hint_not_the_tool() {
        assert_eq!(hint_icon(Some("shell")), "💻");
        assert_eq!(hint_icon(Some("bash")), "🔨");
        assert_eq!(hint_icon(None), "🔨");
    }

    #[test]
    fn memory_urls_are_found_by_their_layer_scheme() {
        for url in [
            "user://preferences",
            "agent://builder",
            "machine://labpc/gpu",
            "project://cookie-agent/release",
        ] {
            assert!(is_memory_url(url), "{url}");
        }
        for text in [
            "user://",
            "https://example.com",
            "agent://a b",
            "src/main.rs",
        ] {
            assert!(!is_memory_url(text), "{text}");
        }
        let header = "Edit memory agent://builder";
        assert_eq!(
            memory_url_span(header).map(|span| &header[span]),
            Some("agent://builder")
        );
        let cut = "Edit memory project://cookie-agent/rel…";
        assert_eq!(
            memory_url_span(cut).map(|span| &cut[span]),
            Some("project://cookie-agent/rel…")
        );
        assert_eq!(memory_url_span("Search memory build"), None);
        assert_eq!(memory_url_span("Fetch xuser://a"), None);
    }

    #[test]
    fn a_results_summary_takes_the_last_exit_code_and_says_when_it_failed() {
        let terminal = |exit_code| {
            Open::Known(DisplayBlock::Terminal {
                segments: Vec::new(),
                exit_code,
                omitted_lines: None,
                full: None,
            })
        };
        let summary =
            super::ResultSummary::of(&[terminal(Some(1)), terminal(None), terminal(Some(0))]);
        assert_eq!(summary.exit_code, Some(0));
        assert!(!summary.failed());
        assert!(super::ResultSummary::of(&[terminal(Some(101))]).failed());
        assert_eq!(
            super::ResultSummary::of(&[]),
            super::ResultSummary::default()
        );
    }
}
