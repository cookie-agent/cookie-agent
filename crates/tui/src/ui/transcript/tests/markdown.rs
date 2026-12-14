use crate::ui::transcript::*;

use crate::markdown::MarkdownDocument;

use crate::state::AssistantChild;

use super::support::*;

#[test]
fn markdown_tables_and_inline_code_render_inside_the_gutter() {
    let state = assistant_state(vec![AssistantChild::Text {
        id: 1,
        version: 0,
        markdown: MarkdownDocument::new(
            "text with `inline code`\n\n| a | b |\n|---|---|\n| 1 | 2 |".to_owned(),
        ),
    }]);
    let layout = transcript_layout(&state, None, 50);
    let rendered = layout
        .lines
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("inline code"));
    assert!(rendered.contains("a"));
    assert!(rendered.contains("b"));
    assert!(
        layout
            .lines
            .iter()
            .all(|line| { unicode_width::UnicodeWidthStr::width(line.to_string().as_str()) <= 50 })
    );

    let table = "| name | details | state |\n|---|---|---|\n| alpha | a long `piledDynamicModel` value → should wrap — cleanly | ready |\n| beta | another long value that has multiple words | waiting |";
    let state = assistant_state(vec![AssistantChild::Text {
        id: 1,
        version: 0,
        markdown: MarkdownDocument::new(table.to_owned()),
    }]);
    for width in [80, 90] {
        let layout = transcript_layout(&state, None, width);
        let lines = layout
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(lines.iter().all(|line| {
            unicode_width::UnicodeWidthStr::width(line.as_str()) <= usize::from(width)
        }));
        let borders = lines
            .iter()
            .filter_map(|line| line.find('│'))
            .collect::<Vec<_>>();
        assert!(borders.windows(2).all(|columns| columns[0] == columns[1]));
    }
}

#[test]
fn markdown_code_bypasses_prose_wrap_and_lists_use_nested_hanging_indents() {
    let state = assistant_state(vec![AssistantChild::Text {
            id: 1,
            version: 0,
            markdown: MarkdownDocument::new(
                "```\nabcdefghijklmnopq\n```\n\n- alpha beta gamma delta\n  - bravo charlie delta echo\n    - charlie delta echo foxtrot"
                    .to_owned(),
            ),
        }]);
    let rendered = transcript_layout(&state, None, 18)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();

    // Code rows never prose-wrap: the band wraps them itself, behind the
    // same blank marker on the first row and the continuation.
    assert!(
        rendered.iter().any(|line| line == "│  abcdefghijklmno"),
        "{rendered:?}"
    );
    assert!(
        rendered.iter().any(|line| line.starts_with("│  pq")),
        "{rendered:?}"
    );
    for (first, continuation) in [
        ("│ • alpha beta", "│   gamma delta"),
        ("│   • bravo", "│     charlie"),
        ("│     • charlie", "│       delta echo"),
    ] {
        assert!(
            rendered.iter().any(|line| line.starts_with(first)),
            "{rendered:?}"
        );
        assert!(
            rendered.iter().any(|line| line.starts_with(continuation)),
            "{rendered:?}"
        );
    }
    assert!(
        rendered
            .iter()
            .all(|line| UnicodeWidthStr::width(line.as_str()) <= 18)
    );
}

#[test]
fn tab_indented_code_expands_to_tab_stops() {
    let state = assistant_state(vec![AssistantChild::Text {
        id: 1,
        version: 0,
        markdown: MarkdownDocument::new("```go\nfunc f() {\n\treturn\n}\n```".to_owned()),
    }]);
    let layout = transcript_layout(&state, None, 40);
    let rendered = snapshot_lines(&layout.lines);
    assert!(!rendered.contains('\t'), "{rendered}");
    assert!(rendered.contains("        return"), "{rendered}");
}

#[test]
fn user_messages_render_markdown_and_keep_typed_newlines() {
    let mut state = assistant_state(Vec::new());
    state.transcript = vec![TranscriptItem::user(
        "fix **this** and `that`\nsecond line\n\n- item",
    )];
    let rendered = transcript_layout(&state, None, 60)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();

    assert_eq!(
        rendered,
        [
            "┌─ You",
            "│ fix this and that",
            "│ second line",
            "│ ",
            "│ • item",
        ]
    );
}

/// A long transcript lays its code out plain and highlights only what is
/// within a viewport of the visible rows, before the frame draws it; code
/// scrolled into view is highlighted in the frame that shows it, on the
/// rows it already had — in the styles a full layout in the same theme
/// gives it, at every colour level.
#[tokio::test]
async fn code_highlights_as_it_comes_into_view() {
    use crate::theme::{ColorLevel, ThemeKind};

    for colors in [
        ColorLevel::TrueColor,
        ColorLevel::Ansi256,
        ColorLevel::Ansi16,
    ] {
        // The test app's theme follows the environment; pin it.
        let theme = Theme::new(ThemeKind::Default, colors);
        code_highlights_as_it_comes_into_view_in(theme).await;
    }
}

async fn code_highlights_as_it_comes_into_view_in(theme: Theme) {
    use cookie_agent_protocol::{AttemptId, EventPayload, RunId, SessionId};

    let mut app = test_app().await;
    app.theme = theme;
    let session = SessionId::new_v7();
    let mut events = vec![session_created(session, 1)];
    let mut seq = 1;
    for turn in 0..40 {
        let run = RunId::new_v7();
        let attempt = AttemptId::new_v7();
        seq += 1;
        events.push(event(
            session,
            seq,
            run,
            EventPayload::UserInputSubmitted {
                content: format!("step {turn}").into(),
                client_input_id: None,
            },
        ));
        seq += 1;
        events.push(attempt_started(session, seq, run, attempt, None));
        seq += 1;
        let code = (0..6)
            .map(|line| format!("    let value_{turn}_{line} = compute({line});\n"))
            .collect::<String>();
        events.push(turn_committed(
            session,
            seq,
            run,
            attempt,
            seq,
            vec![text_part(&format!("Turn {turn}:\n\n```rust\n{code}```\n"))],
            Vec::new(),
            None,
        ));
    }
    assert!(app.store.rebuild_session(session, 0, events));
    app.selected = Some(session);

    let code_rows = |app: &App| {
        let width = app.layout_cache.key.expect("laid out").width;
        let reference = transcript_layout_with(
            &app.store.sessions[&session],
            None,
            width,
            &app.theme,
            &crate::markdown::SyntectHighlighter::default(),
        )
        .lines
        .into_iter()
        .filter(|line| line.to_string().contains("let value_"))
        .map(|line| (line.to_string(), line))
        .collect::<std::collections::HashMap<_, _>>();
        // Every code row, with whether it is highlighted as a full layout
        // would highlight it.
        let rows = app
            .layout_cache
            .layout
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.to_string().contains("let value_"))
            .map(|(index, line)| (index, reference[&line.to_string()] == *line))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), reference.len());
        rows
    };
    let visible = |app: &App| {
        let offset = app.conversation_scroll.offset;
        let height = usize::from(app.hit_map.conversation.expect("drawn").height);
        offset..offset + height
    };

    frame_rows(&mut app, 100, 30);
    let rows = code_rows(&app);
    let view = visible(&app);
    assert!(view.start > 0, "the transcript overflows the view");
    for (index, highlighted) in &rows {
        if view.contains(index) {
            assert!(
                highlighted,
                "visible code row {index} is highlighted ({:?})",
                app.theme.key()
            );
        }
    }
    assert!(
        rows.iter().any(|(_, highlighted)| !highlighted),
        "code far out of view stays plain ({:?})",
        app.theme.key()
    );

    app.conversation_scroll.top();
    frame_rows(&mut app, 100, 30);
    let view = visible(&app);
    assert_eq!(view.start, 0);
    for (index, highlighted) in code_rows(&app) {
        if view.contains(&index) {
            assert!(
                highlighted,
                "code row {index} scrolled into view is highlighted ({:?})",
                app.theme.key()
            );
        }
    }
}

/// A reply's rows as text, laid out at `width`.
fn reply_rows(markdown: &str, width: u16) -> Vec<String> {
    let state = assistant_state(vec![AssistantChild::Text {
        id: 1,
        version: 0,
        markdown: MarkdownDocument::new(markdown.to_owned()).finished(),
    }]);
    transcript_layout(&state, None, width)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// The display column `needle` starts at in the first row holding it.
fn column_of(rows: &[String], needle: &str) -> usize {
    let row = rows
        .iter()
        .find(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} in {rows:#?}"));
    unicode_width::UnicodeWidthStr::width(&row[..row.find(needle).unwrap()])
}

/// Every row of a quote keeps its bar, wrapped rows included, and a list
/// in a quote starts on the quote's first row.
#[test]
fn quotes_keep_their_bar_on_every_wrapped_row() {
    let rows = reply_rows(
        "> This is a long quoted paragraph that should wrap across several rows of the narrow terminal.\n\n> - item one that is long enough to wrap around the narrow width here\n",
        40,
    );
    let quoted = rows
        .iter()
        .filter(|row| row.trim_start_matches(['│', ' ']).starts_with('>'))
        .collect::<Vec<_>>();
    // The reply's rows, under its header.
    let text_rows = rows
        .iter()
        .filter(|row| row.starts_with('│') && row.chars().any(char::is_alphabetic))
        .collect::<Vec<_>>();
    assert!(text_rows.len() >= 5, "{rows:#?}");
    assert_eq!(quoted.len(), text_rows.len(), "{rows:#?}");
    assert!(
        quoted.iter().all(|row| row
            .trim_start_matches(['│', ' ', '>'])
            .chars()
            .any(|c| !c.is_whitespace())),
        "an empty quote row: {rows:#?}"
    );
    // The list item's wrapped rows hang under its text, behind the bar.
    assert_eq!(
        column_of(&rows, "wrap around").min(column_of(&rows, "item one")),
        column_of(&rows, "item one"),
        "{rows:#?}"
    );
}

/// The bars a quote repeats on its wrapped rows are layout: the quoted
/// paragraph and list item copy as the lines they were written as.
#[test]
fn wrapped_quotes_copy_as_their_lines() {
    let state = assistant_state(vec![AssistantChild::Text {
        id: 1,
        version: 0,
        markdown: MarkdownDocument::new(
            "> This is a long quoted paragraph that should wrap across several rows of the narrow terminal.\n\n> - item one that is long enough to wrap around the narrow width here\n"
                .to_owned(),
        )
        .finished(),
    }]);
    let lines = transcript_layout(&state, None, 40).lines;
    let copied = extract_selection(
        &lines,
        (0, 0),
        (lines.len() - 1, u16::MAX),
        &Theme::default(),
    );
    assert!(
        copied.contains(
            "This is a long quoted paragraph that should wrap across several rows of the narrow terminal."
        ),
        "{copied:?}"
    );
    assert!(
        copied.contains("item one that is long enough to wrap around the narrow width here"),
        "{copied:?}"
    );
}

/// A nested list stands under its parent item's text, whatever the width
/// of the parent's marker.
#[test]
fn nested_lists_stand_under_their_parent_items_text() {
    let rows = reply_rows("1. first\n   - child a\n10. tenth\n    - child b\n", 60);
    assert_eq!(column_of(&rows, "• child a"), column_of(&rows, "first"));
    assert_eq!(column_of(&rows, "• child b"), column_of(&rows, "tenth"));
}

/// Code and tables in a list item stand under the item's text.
#[test]
fn code_and_tables_in_a_list_item_stay_in_the_item() {
    for theme in [
        Theme::default(),
        Theme::new(
            crate::theme::ThemeKind::Default,
            crate::theme::ColorLevel::None,
        ),
    ] {
        let state = assistant_state(vec![AssistantChild::Text {
            id: 1,
            version: 0,
            markdown: MarkdownDocument::new(
                "1. Install it:\n\n   ```bash\n   cargo install foo\n   ```\n2. Run it\n\n- item\n\n  | a | b |\n  |---|---|\n  | 1 | 2 |\n"
                    .to_owned(),
            )
            .finished(),
        }]);
        let layout =
            transcript_layout_with(&state, None, 60, &theme, &crate::markdown::PlainHighlighter);
        let rows = layout
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(
            column_of(&rows, "cargo install") >= column_of(&rows, "Install it"),
            "{rows:#?}"
        );
        assert!(
            column_of(&rows, "┌") >= column_of(&rows, "item"),
            "{rows:#?}"
        );
        // A copy of the code row is the code alone.
        let row = layout
            .lines
            .iter()
            .find(|line| line.to_string().contains("cargo install"))
            .unwrap();
        assert_eq!(
            extract_line(row, 0, u16::MAX, &theme).as_deref(),
            Some("cargo install foo")
        );
    }
}

/// An autolink or a bare URL shows its URL once; a link with other text
/// shows where it goes after it.
#[test]
fn links_show_their_url_once() {
    let rows = reply_rows(
        "<https://example.com/docs> and https://example.com/bare plus [the guide](https://example.com/guide).",
        120,
    )
    .join("\n");
    assert_eq!(
        rows.matches("https://example.com/docs").count(),
        1,
        "{rows}"
    );
    assert_eq!(
        rows.matches("https://example.com/bare").count(),
        1,
        "{rows}"
    );
    assert_eq!(
        rows.matches("https://example.com/guide").count(),
        1,
        "{rows}"
    );
    assert!(rows.contains("the guide"), "{rows}");
}

/// `<br>` breaks a table cell's line, a `<details>` block shows its summary
/// and not its tags, and footnotes show their label.
#[test]
fn html_breaks_details_and_footnotes_render_as_meant() {
    let rows = reply_rows(
        "| n | text |\n|---|---|\n| 1 | first line<br>second line |\n\n<details>\n<summary>More</summary>\n\nHidden text.\n\n</details>\n\nClaim.[^1]\n\n[^1]: The source.\n",
        60,
    );
    let text = rows.join("\n");
    assert!(!text.contains("<br>"), "{text}");
    assert!(
        !text.contains("<details>") && !text.contains("<summary>"),
        "{text}"
    );
    assert!(!text.contains("[^1]"), "{text}");
    let first = rows
        .iter()
        .position(|row| row.contains("first line"))
        .unwrap();
    let second = rows
        .iter()
        .position(|row| row.contains("second line"))
        .unwrap();
    assert_eq!(second, first + 1, "{text}");
    assert!(
        text.contains("More") && text.contains("Hidden text."),
        "{text}"
    );
    assert_eq!(text.matches("[1]").count(), 2, "{text}");
}

/// Text in a script without spaces fills the row it starts on.
#[test]
fn cjk_text_after_latin_words_fills_the_row() {
    let rows = reply_rows(
        "Some English then 这是一个很长的中文句子没有空格需要在任意位置换行才可以，对吧。",
        40,
    );
    let first = rows.iter().find(|row| row.contains("English")).unwrap();
    assert!(first.contains("这是"), "{rows:#?}");
    assert!(
        rows.iter()
            .all(|row| unicode_width::UnicodeWidthStr::width(row.as_str()) <= 40),
        "{rows:#?}"
    );
    // Punctuation stays with what it follows.
    assert!(
        rows.iter()
            .all(|row| !row.trim_start_matches(['│', ' ']).starts_with(['，', '。'])),
        "{rows:#?}"
    );
}

/// A long user message shows its first rows and a row that shows the
/// rest; expanded, all of it and a row that folds it again. One a little
/// longer than the fold shows whole.
#[test]
fn long_user_messages_fold_behind_a_toggle_row() {
    let mut state = assistant_state(Vec::new());
    let text = (1..=40)
        .map(|line| format!("log line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    state.transcript = vec![TranscriptItem::user(&text)];
    let seq = match &state.transcript[0] {
        TranscriptItem::User { seq, .. } => *seq,
        _ => unreachable!(),
    };
    let layout = transcript_layout(&state, None, 60);
    let rows = layout
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let shown = rows.iter().filter(|row| row.contains("log line")).count();
    assert!((10..40).contains(&shown), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains("log line 1")));
    assert!(!rows.iter().any(|row| row.contains("log line 40")));
    let fold = layout
        .regions
        .iter()
        .find(|region| region.id == BlockId::UserMore(seq))
        .expect("a fold row");
    assert_eq!(fold.start_line, rows.len() - 1, "{rows:#?}");
    assert!(rows[fold.start_line].contains(&(40 - shown).to_string()));

    let expanded = HashSet::from([BlockId::UserMore(seq)]);
    let layout = transcript_layout(&state, Some(&expanded), 60);
    let rows = layout
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter().filter(|row| row.contains("log line")).count(),
        40
    );
    assert!(
        layout
            .regions
            .iter()
            .any(|region| region.id == BlockId::UserMore(seq))
    );

    let text = (1..=13)
        .map(|line| format!("log line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    state.transcript = vec![TranscriptItem::user(&text)];
    let layout = transcript_layout(&state, None, 60);
    assert!(
        layout
            .regions
            .iter()
            .all(|region| !matches!(region.id, BlockId::UserMore(_)))
    );
}

/// The URLs a reply shows are links on screen: one cut where it fills its
/// row goes on with the next row's first word, wherever that row's text
/// starts.
#[test]
fn urls_on_screen_link_across_wrapped_rows() {
    let url = "https://example.com/a/very/long/path/that/keeps/going/and/going";
    let state = assistant_state(vec![AssistantChild::Text {
        id: 1,
        version: 0,
        markdown: MarkdownDocument::new(format!(
            "See {url}. And http://short.example too.\n\n- in a list {url}\n"
        ))
        .finished(),
    }]);
    let width = 40;
    let layout = transcript_layout(&state, None, width);
    let viewport = Rect::new(0, 0, width, 100);
    let links = link_hits(
        |index| layout.lines.get(index),
        layout.lines.len(),
        viewport,
        0,
    );
    let urls = links
        .iter()
        .map(|link| link.url.as_str())
        .collect::<Vec<_>>();
    assert_eq!(urls, [url, "http://short.example", url], "{links:#?}");
    assert!(links[0].rects.len() >= 2, "{links:#?}");
    assert!(links[2].rects.len() >= 2, "{links:#?}");
    assert_eq!(links[1].rects.len(), 1);
    // Each piece covers the text it is on.
    for link in &links {
        let covered = link
            .rects
            .iter()
            .map(|rect| {
                let row = layout.lines[usize::from(rect.y)].to_string();
                let start = row
                    .char_indices()
                    .scan(0usize, |columns, (at, character)| {
                        let column = *columns;
                        *columns += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
                        Some((at, column))
                    })
                    .find(|(_, column)| *column == usize::from(rect.x))
                    .map(|(at, _)| at)
                    .unwrap();
                row[start..]
                    .chars()
                    .take(usize::from(rect.width))
                    .collect::<String>()
            })
            .collect::<String>();
        assert_eq!(covered, link.url);
    }
}
