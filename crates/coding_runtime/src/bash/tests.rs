use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use cookie_agent_engine::events::OutputHub;
use cookie_agent_engine::permissions::PermissionPipeline;
use cookie_agent_protocol::{
    AgentDocumentSource, AgentId, AgentMode, AgentSnapshot, DisplayBlock, DisplayDelta, Open,
    OutputStream, PermissionAction, PermissionEffect, PermissionRule, RunId, SessionId,
    Sha256Digest, TerminalSegment, TerminalStream, ToolCallId, WildcardPattern,
};
use cookie_agent_runtime_api::{ToolCall, ToolError, ToolPreparationContext, ToolProvider};
use tokio::io::AsyncWriteExt;

use super::{
    BashArgs, BashExecutor, BashTool, MergedOutput, PREVIEW_REDRAW_INTERVAL, Preview, read_output,
    resolve_executable, resolve_executable_in_path, terminal_chunks,
};

fn segment(stream: TerminalStream, text: &str) -> TerminalSegment {
    TerminalSegment {
        stream,
        text: text.into(),
    }
}

#[test]
fn the_title_holds_the_whole_command_for_clients_to_cut() {
    let tool = BashTool::new(&crate::test_workspace(std::env::temp_dir()));
    let command = format!(
        "cargo test --locked --workspace {}",
        "--package x ".repeat(12)
    );
    let presentation = tool.presentation(&ToolCall {
        id: ToolCallId::new_v7(),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": format!("{command}\n  && echo done") }),
    });
    let one_line = format!("{} && echo done", command.trim_end());
    assert_eq!(presentation.title.as_str(), format!("Run `{one_line}`"));
    assert_eq!(
        presentation
            .primary_argument
            .as_ref()
            .map(|argument| argument.as_str()),
        Some(one_line.as_str())
    );
}

#[test]
fn permission_resource_is_the_command() {
    let tool = BashTool::new(&crate::test_workspace(std::env::temp_dir()));
    assert_eq!(
        tool.get_permission_resource("bash", &serde_json::json!({"command":"git status"}))
            .expect("permission resource"),
        (Some("bash"), Some("git status".into()))
    );
    assert!(matches!(
        tool.get_permission_resource("bash", &serde_json::json!({"command":"   "})),
        Err(ToolError::Failed(_))
    ));
}

#[test]
fn display_argument_is_a_one_line_command_that_keeps_and_segments() {
    let tool = BashTool::new(&crate::test_workspace(std::env::temp_dir()));
    assert_eq!(
        tool.get_display_argument(
            "bash",
            &serde_json::json!({"command":"git status && cargo test"})
        )
        .expect("compound"),
        "git status && cargo test"
    );
    assert_eq!(
        tool.get_display_argument(
            "bash",
            &serde_json::json!({"command":"git\n  status &&\ncargo test"})
        )
        .expect("multiline"),
        "git status && cargo test"
    );
    assert!(matches!(
        tool.get_display_argument("bash", &serde_json::json!({"command":"   "})),
        Err(ToolError::Failed(_))
    ));
}

/// A bash call prepared for `command`, identified as the daemon identifies
/// it.
async fn prepare(root: &Path, command: &str) -> cookie_agent_runtime_api::PreparedTool {
    let tool = BashTool::new(&crate::test_workspace(root));
    let prepared = tool
        .prepare(
            ToolPreparationContext {
                session: SessionId::new_v7(),
                run: RunId::new_v7(),
                origin: crate::test_coding_origin(root),
                turn_context: crate::test_turn_context(),
            },
            ToolCall {
                id: ToolCallId::new_v7(),
                name: "bash".into(),
                arguments: serde_json::json!({"command":command}),
            },
        )
        .await
        .expect("prepare");
    crate::identified(&tool, "bash", root, prepared)
}

fn policy(rules: Vec<PermissionRule>) -> AgentSnapshot {
    AgentSnapshot {
        agent: AgentId::new("test").expect("agent id"),
        mode: AgentMode::Primary,
        description: "Test agent".into(),
        document_source: AgentDocumentSource::User,
        document_fingerprint: Sha256Digest::of_bytes(b"test document"),
        composed_prompt: "Test permission evaluation.\n".into(),
        prompt_fingerprint: Sha256Digest::of_bytes(b"Test permission evaluation.\n"),
        max_output_tokens: 0,
        permissions: rules,
        delegation: None,
        fallback_chain: Vec::new(),
        selected_suffix_start: 0,
        exposure: Default::default(),
    }
}

fn rule(action: PermissionAction, resource: &str, effect: PermissionEffect) -> PermissionRule {
    PermissionRule {
        runtime: None,
        action,
        resource: WildcardPattern::new(resource).expect("wildcard"),
        effect,
    }
}

#[tokio::test]
async fn whole_command_label_is_one_resource() {
    let root = tempfile::tempdir().expect("root");
    let prepared = prepare(root.path(), "echo one; echo one").await;
    assert_eq!(
        prepared.policy_labels(),
        [Some("echo one; echo one".into())]
    );
    assert_eq!(
        prepared.operation().resources()[0].capability,
        PermissionAction::BASH
    );
    assert_eq!(
        prepared.normalized_arguments(),
        &serde_json::json!({"command":"echo one; echo one","timeout":120_000})
    );
}

#[tokio::test]
async fn bash_never_produces_read_or_write_resources() {
    let root = tempfile::tempdir().expect("root");
    for command in [
        "cat .env",
        "ls ordinary/",
        "rm -rf build/",
        "ls | tee out.txt",
    ] {
        let prepared = prepare(root.path(), command).await;
        assert_eq!(
            prepared.operation().resources()[0].capability,
            PermissionAction::BASH
        );
    }
    let env = prepare(root.path(), "cat .env").await;
    assert_eq!(env.policy_labels(), [Some("cat .env".into())]);
    let decision = PermissionPipeline::default().decide_operation(
        &policy(vec![
            rule(PermissionAction::BASH, "*", PermissionEffect::Allow),
            rule(PermissionAction::BASH, "cat *", PermissionEffect::Deny),
        ]),
        env.operation(),
        env.policy_labels(),
        Some(root.path()),
    );
    assert_eq!(decision.effect, PermissionEffect::Deny);
}

#[tokio::test]
async fn compound_command_is_one_whole_command_resource() {
    let root = tempfile::tempdir().expect("root");
    let prepared = prepare(root.path(), "git status && rm -rf x").await;
    assert_eq!(
        prepared.policy_labels(),
        [Some("git status && rm -rf x".into())]
    );
    assert_eq!(
        prepared.normalized_arguments(),
        &serde_json::json!({"command":"git status && rm -rf x","timeout":120_000})
    );
}

#[tokio::test]
async fn git_star_matches_a_compound_command_by_wildcard_rules() {
    let root = tempfile::tempdir().expect("root");
    let prepared = prepare(root.path(), "git status && rm -rf x").await;
    let decision = PermissionPipeline::default().decide_operation(
        &policy(vec![rule(
            PermissionAction::BASH,
            "git *",
            PermissionEffect::Allow,
        )]),
        prepared.operation(),
        prepared.policy_labels(),
        Some(root.path()),
    );
    assert_eq!(decision.effect, PermissionEffect::Allow);
}

#[tokio::test]
async fn prefix_rm_star_does_not_match_a_compound_git_command() {
    let root = tempfile::tempdir().expect("root");
    let prepared = prepare(root.path(), "git status && rm -rf x").await;
    let decision = PermissionPipeline::default().decide_operation(
        &policy(vec![
            rule(PermissionAction::BASH, "*", PermissionEffect::Allow),
            rule(PermissionAction::BASH, "rm *", PermissionEffect::Deny),
        ]),
        prepared.operation(),
        prepared.policy_labels(),
        Some(root.path()),
    );
    assert_eq!(decision.effect, PermissionEffect::Allow);
}

#[tokio::test]
async fn containment_rm_denies_a_compound_command() {
    let root = tempfile::tempdir().expect("root");
    let prepared = prepare(root.path(), "git status && rm -rf x").await;
    let decision = PermissionPipeline::default().decide_operation(
        &policy(vec![
            rule(PermissionAction::BASH, "*", PermissionEffect::Allow),
            rule(PermissionAction::BASH, "*rm*", PermissionEffect::Deny),
        ]),
        prepared.operation(),
        prepared.policy_labels(),
        Some(root.path()),
    );
    assert_eq!(decision.effect, PermissionEffect::Deny);
}

#[tokio::test]
async fn simple_command_is_matched_as_itself() {
    let root = tempfile::tempdir().expect("root");
    let prepared = prepare(root.path(), "pwd").await;
    assert_eq!(prepared.policy_labels(), [Some("pwd".into())]);
    let decision = PermissionPipeline::default().decide_operation(
        &policy(vec![rule(
            PermissionAction::BASH,
            "pwd",
            PermissionEffect::Allow,
        )]),
        prepared.operation(),
        prepared.policy_labels(),
        Some(root.path()),
    );
    assert_eq!(decision.effect, PermissionEffect::Allow);
}

#[tokio::test]
async fn complex_shell_constructs_keep_every_resource_on_bash() {
    let root = tempfile::tempdir().expect("root");
    for command in ["git status", "ls && rm x", "ls > out", "cat $(f)"] {
        let prepared = prepare(root.path(), command).await;
        assert_eq!(
            prepared.operation().resources()[0].capability,
            PermissionAction::BASH
        );
    }
}

#[test]
fn fake_path_swap_cannot_change_prepared_executable() {
    let root = tempfile::tempdir().expect("root");
    let bin = root.path().join("bin");
    fs::create_dir(&bin).expect("bin");
    let executable = bin.join("bash");
    fs::write(&executable, "#!/bin/sh\nexit 0\n").expect("executable");
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("mode");
    let path = resolve_executable_in_path("bash", bin.as_os_str()).expect("resolve");
    let prepared = crate::fs_cap::prepare_existing(Path::new("/"), &path).expect("prepare");
    fs::rename(&executable, bin.join("old-bash")).expect("swap old");
    fs::write(&executable, "#!/bin/sh\nexit 42\n").expect("replacement");
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("mode");
    // Execution goes through the descriptor held since preparation.
    assert_eq!(
        fs::read_to_string(prepared.proc_fd_path()).expect("prepared executable"),
        "#!/bin/sh\nexit 0\n"
    );
}

#[tokio::test]
async fn output_reader_preserves_utf8_across_pipe_reads_and_flushes() {
    let root = tempfile::tempdir().unwrap();
    let call_id = ToolCallId::new_v7();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
    let hub = OutputHub::new(call_id, 64 * 1024);
    let progress = cookie_agent_engine::testing::capturing_progress_sink(
        sender,
        hub.clone(),
        root.path().join("artifacts"),
        cookie_agent_protocol::ToolOutputDeclaration::Named {
            streams: vec!["stdout".into(), "stderr".into()],
        },
    )
    .await
    .unwrap();
    let (mut writer, reader) = tokio::io::duplex(64);
    let merged = std::sync::Arc::new(tokio::sync::Mutex::new(super::MergedOutput::default()));
    let reading = tokio::spawn(read_output(
        reader,
        OutputStream::Stdout,
        progress,
        call_id,
        Some(merged.clone()),
    ));
    writer.write_all(&[0xe2]).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(75)).await;
    assert!(receiver.try_recv().is_err());
    writer.write_all(&[0x82, 0xac, b'\n']).await.unwrap();
    writer.shutdown().await.unwrap();
    reading.await.unwrap().unwrap();
    assert_eq!(
        merged.lock().await.segments,
        [segment(TerminalStream::Stdout, "€\n")]
    );
    assert_eq!(
        receiver
            .recv()
            .await
            .unwrap()
            .display
            .as_ref()
            .and_then(DisplayDelta::append_text),
        Some("\u{20ac}\n")
    );
    let (snapshot, _) = hub.subscribe(OutputStream::Stdout, 1);
    assert_eq!(snapshot.end_offset, 4);
    assert_eq!(snapshot.chunks[0].data, "4oKsCg==");
}

#[tokio::test]
async fn output_reader_streams_bounded_display_without_buffering_full_output() {
    let root = tempfile::tempdir().unwrap();
    let call_id = ToolCallId::new_v7();
    let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel(2_048);
    let progress = cookie_agent_engine::testing::capturing_progress_sink(
        progress_tx,
        OutputHub::new(call_id, 64 * 1024),
        root.path().join("artifacts"),
        cookie_agent_protocol::ToolOutputDeclaration::Named {
            streams: vec!["stdout".into(), "stderr".into()],
        },
    )
    .await
    .unwrap();
    let (mut writer, reader) = tokio::io::duplex(2 * 1024 * 1024);
    let merged = std::sync::Arc::new(tokio::sync::Mutex::new(super::MergedOutput::default()));
    let read = tokio::spawn(read_output(
        reader,
        OutputStream::Stdout,
        progress,
        call_id,
        Some(std::sync::Arc::clone(&merged)),
    ));
    writer.write_all(b"first\n").await.expect("first output");
    let first = tokio::time::timeout(std::time::Duration::from_millis(250), progress_rx.recv())
        .await
        .expect("first chunk timeout")
        .expect("first chunk");
    assert_eq!(
        first.display.as_ref().and_then(DisplayDelta::append_text),
        Some("first\n")
    );
    assert!(!read.is_finished());

    let overflow = vec![b'x'; cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES * 2 + 1];
    writer.write_all(&overflow).await.expect("overflow output");
    writer.shutdown().await.expect("output eof");
    drop(writer);

    let mut chunks = vec![first];
    while let Some(progress) = progress_rx.recv().await {
        chunks.push(progress);
    }
    read.await.expect("reader task").expect("read complete");
    assert!(merged.lock().await.bytes <= cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES);
    assert!(merged.lock().await.truncated);
    assert!(chunks.iter().all(|progress| {
        progress
            .display
            .as_ref()
            .and_then(DisplayDelta::append_text)
            .is_none_or(|chunk| chunk.len() <= DisplayDelta::MAX_APPEND_BYTES)
    }));
    assert!(
        chunks
            .iter()
            .filter_map(|progress| progress.display.as_ref()?.append_text())
            .map(str::len)
            .sum::<usize>()
            <= cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES
    );
}

#[tokio::test]
async fn real_bash_completion_keeps_read_order_and_nonzero_exits_are_data() {
    use cookie_agent_runtime_api::PreparedExecutor;
    for status in [0, 1, 7] {
        let root = tempfile::tempdir().unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        let call_id = ToolCallId::new_v7();
        let executable = resolve_executable("bash").unwrap();
        let executor = BashExecutor {
            tool_call_id: call_id,
            args: BashArgs {
                command: format!(
                    "for i in 1 2 3; do printf 'stdout %s\\n' \"$i\"; sleep 0.04; printf 'stderr %s é\\n' \"$i\" >&2; sleep 0.04; done; exit {status}"
                ),
                timeout: 2_000,
            },
            cwd: crate::fs_cap::prepare_existing(Path::new("/"), root.path()).unwrap(),
            executable: crate::fs_cap::prepare_existing(Path::new("/"), &executable).unwrap(),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::channel(128);
        let mut context = cookie_agent_engine::testing::tool_execution_context(
            artifacts.path().join("artifacts"),
            crate::test_turn_context(),
        )
        .unwrap();
        context.progress = cookie_agent_engine::testing::capturing_progress_sink(
            sender,
            OutputHub::new(call_id, 64 * 1024),
            artifacts.path().join("streams"),
            cookie_agent_protocol::ToolOutputDeclaration::Named {
                streams: vec!["stdout".into(), "stderr".into()],
            },
        )
        .await
        .unwrap();
        let completion = Box::new(executor).execute(context).await.unwrap();
        assert!(!completion.failed, "exit {status} is command data");
        assert_eq!(completion.result.metadata["status"], status);
        assert_eq!(completion.result.metadata["success"], status == 0);
        let mut previews = String::new();
        let mut live = cookie_agent_protocol::LiveDisplay::default();
        while let Some(progress) = receiver.recv().await {
            if let Some(display) = progress.display {
                if let DisplayDelta::Append { text, stream, .. } = &display {
                    // Each append names the stream its text came from.
                    let expected = if text.starts_with("stderr") {
                        TerminalStream::Stderr
                    } else {
                        TerminalStream::Stdout
                    };
                    assert_eq!(*stream, Some(expected));
                    previews.push_str(text);
                }
                live.admit(display).expect("progress applies");
            }
        }
        // Writes arrive less than 50 ms apart, so flush-order capture would group them.
        let mut expected = String::new();
        for index in 1..=3 {
            let stdout = format!("stdout {index}\n");
            let stderr = format!("stderr {index} é\n");
            assert!(previews.contains(&stdout));
            assert!(previews.contains(&stderr));
            expected.push_str(&stdout);
            expected.push_str(&stderr);
        }
        // Progress builds one terminal block, its segments in read order.
        let [Open::Known(DisplayBlock::Terminal { segments, .. })] = live.blocks() else {
            panic!("progress shows one terminal block: {:?}", live.blocks());
        };
        assert_eq!(segments.len(), 6);
        let [
            Open::Known(DisplayBlock::Terminal {
                segments: final_segments,
                exit_code,
                omitted_lines: None,
                full: None,
            }),
        ] = completion.result.display.as_slice()
        else {
            panic!("the result is one terminal block");
        };
        assert_eq!(final_segments, segments);
        assert_eq!(*exit_code, Some(status));
        expected.push_str(&format!("[exit code {status}]"));
        assert_eq!(
            cookie_agent_protocol::display_text(&completion.result.display),
            expected
        );
    }
}

#[test]
fn a_carriage_return_erases_the_open_line_of_every_stream() {
    let mut merged = MergedOutput::default();
    merged.append(TerminalStream::Stdout, "one\nget ");
    merged.append(TerminalStream::Stderr, "\u{1b}[2m10%");
    merged.erase_open_line();
    merged.append(TerminalStream::Stdout, "get 20%");
    assert_eq!(
        merged.segments,
        [
            segment(TerminalStream::Stdout, "one\n"),
            segment(TerminalStream::Stderr, "\u{1b}[2m"),
            segment(TerminalStream::Stdout, "get 20%"),
        ]
    );
    assert_eq!(merged.bytes, "one\n\u{1b}[2mget 20%".len());
}

#[tokio::test]
async fn the_live_display_shows_a_redrawn_line_at_most_once_per_interval() {
    let start = tokio::time::Instant::now();
    let mut preview = Preview::default();
    let mut shown = String::new();
    let mut feed = |piece: &str, after: std::time::Duration| {
        if let Some(text) = preview.text(piece, start + after) {
            shown.push_str(&text);
        }
    };
    let tick = PREVIEW_REDRAW_INTERVAL / 4;
    feed("get 10%", std::time::Duration::ZERO);
    feed("\rget 20%", tick);
    feed("\rget 30%", tick * 2);
    feed("\rget 40%", tick * 3);
    feed("\rget 50%", tick * 6);
    feed("\rget 100%\ndone\n", tick * 7);
    assert_eq!(shown, "get 10%\nget 20%\nget 50%\nget 100%\ndone\n");
}

#[tokio::test]
async fn a_progress_bar_leaves_its_last_state_in_the_display() {
    let root = tempfile::tempdir().unwrap();
    let call_id = ToolCallId::new_v7();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
    let progress = cookie_agent_engine::testing::capturing_progress_sink(
        sender,
        OutputHub::new(call_id, 64 * 1024),
        root.path().join("artifacts"),
        cookie_agent_protocol::ToolOutputDeclaration::Named {
            streams: vec!["stdout".into(), "stderr".into()],
        },
    )
    .await
    .unwrap();
    let (mut writer, reader) = tokio::io::duplex(1024);
    let merged = std::sync::Arc::new(tokio::sync::Mutex::new(MergedOutput::default()));
    let reading = tokio::spawn(read_output(
        reader,
        OutputStream::Stderr,
        progress,
        call_id,
        Some(merged.clone()),
    ));
    for percent in [10, 20, 30] {
        writer
            .write_all(format!("\rget {percent}%").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
    }
    writer.write_all(b"\rget 100%\ndone\n").await.unwrap();
    writer.shutdown().await.unwrap();
    reading.await.unwrap().unwrap();
    assert_eq!(
        merged.lock().await.segments,
        [segment(TerminalStream::Stderr, "get 100%\ndone\n")]
    );
    let mut shown = String::new();
    while let Ok(progress) = receiver.try_recv() {
        if let Some(text) = progress
            .display
            .as_ref()
            .and_then(DisplayDelta::append_text)
        {
            shown.push_str(text);
        }
    }
    assert!(shown.ends_with("get 100%\ndone\n"), "{shown:?}");
    assert!(!shown.contains("%get"), "{shown:?}");
}

#[test]
fn merged_display_bounds_unicode_and_keeps_exit_status() {
    let mut merged = MergedOutput::default();
    merged.append(
        TerminalStream::Stdout,
        &"a".repeat(cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES - 1),
    );
    merged.append(TerminalStream::Stdout, "é");
    merged.append(TerminalStream::Stderr, "z\nlast");
    let DisplayBlock::Terminal {
        segments,
        exit_code,
        omitted_lines,
        ..
    } = merged.into_block(Some(1))
    else {
        panic!("a terminal block");
    };
    assert_eq!(segments.len(), 1, "capture remains a prefix after overflow");
    assert_eq!(
        segments[0].text.len(),
        cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES - 1
    );
    assert_eq!(exit_code, Some(1));
    // The dropped `éz` line and the unfinished `last`.
    assert_eq!(omitted_lines, Some(2));
}

#[test]
fn a_merged_display_of_many_lines_fits_the_budget_as_one_block() {
    let mut merged = MergedOutput::default();
    merged.append(
        TerminalStream::Stdout,
        &"\"\n".repeat(cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES / 2),
    );
    let block = crate::display::fit_block(merged.into_block(Some(2)), None).unwrap();
    let display = vec![Open::Known(block)];
    assert!(
        serde_json::to_vec(&display).unwrap().len() <= cookie_agent_protocol::DISPLAY_BUDGET_BYTES
    );
    assert_eq!(
        cookie_agent_protocol::fit_result_display(display.clone()),
        display
    );
    let [
        Open::Known(DisplayBlock::Terminal {
            exit_code: Some(2),
            omitted_lines: Some(omitted),
            ..
        }),
    ] = display.as_slice()
    else {
        panic!("a cut terminal block keeps its exit code");
    };
    assert!(*omitted > 0);
}

#[test]
fn terminal_display_keeps_sgr_colour_and_strips_other_sequences() {
    let mut merged = MergedOutput::default();
    merged.append(
        TerminalStream::Stdout,
        &cookie_agent_protocol::sanitize_terminal_text(
            "\u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7} \u{1b}[2Jdone\r\n",
        ),
    );
    assert_eq!(
        merged.segments,
        [segment(
            TerminalStream::Stdout,
            "\u{1b}[31mred\u{1b}[0m  done\n"
        )]
    );
    // Appends are cut between sequences, never inside one.
    let coloured = "\u{1b}[1;31mx\u{1b}[0m".repeat(400);
    let chunks = terminal_chunks(&coloured);
    assert!(chunks.len() > 1);
    assert_eq!(chunks.concat(), coloured);
    for chunk in &chunks {
        assert!(chunk.len() <= DisplayDelta::MAX_APPEND_BYTES);
        assert!(cookie_agent_protocol::is_terminal_safe(chunk));
        assert!(chunk.starts_with('\u{1b}'));
    }
}

#[tokio::test]
async fn an_escape_split_across_reads_reaches_the_display_whole() {
    let root = tempfile::tempdir().unwrap();
    let call_id = ToolCallId::new_v7();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
    let progress = cookie_agent_engine::testing::capturing_progress_sink(
        sender,
        OutputHub::new(call_id, 64 * 1024),
        root.path().join("artifacts"),
        cookie_agent_protocol::ToolOutputDeclaration::Named {
            streams: vec!["stdout".into(), "stderr".into()],
        },
    )
    .await
    .unwrap();
    let (mut writer, reader) = tokio::io::duplex(64);
    let merged = std::sync::Arc::new(tokio::sync::Mutex::new(MergedOutput::default()));
    let reading = tokio::spawn(read_output(
        reader,
        OutputStream::Stderr,
        progress,
        call_id,
        Some(merged.clone()),
    ));
    writer.write_all(b"\x1b[3").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(75)).await;
    writer.write_all(b"1mred\x1b[0m\n").await.unwrap();
    writer.shutdown().await.unwrap();
    reading.await.unwrap().unwrap();
    assert_eq!(
        merged.lock().await.segments,
        [segment(TerminalStream::Stderr, "\u{1b}[31mred\u{1b}[0m\n")]
    );
    let mut appended = String::new();
    while let Ok(progress) = receiver.try_recv() {
        if let Some(DisplayDelta::Append { text, stream, .. }) = progress.display {
            assert_eq!(stream, Some(TerminalStream::Stderr));
            appended.push_str(&text);
        }
    }
    assert_eq!(appended, "\u{1b}[31mred\u{1b}[0m\n");
}

#[tokio::test]
async fn signalled_bash_is_still_a_tool_failure() {
    let root = tempfile::tempdir().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let prepared = prepare(root.path(), "kill -TERM $$").await;
    let context = cookie_agent_engine::testing::tool_execution_context(
        artifacts.path().join("artifacts"),
        crate::test_turn_context(),
    )
    .unwrap();
    let error = prepared.execute_for_test(context).await.unwrap_err();
    assert!(
        error.to_string().contains("terminated by signal 15"),
        "{error}"
    );
}

#[tokio::test]
async fn real_bash_timeout_drains_progress_before_terminal_completion() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let root = tempfile::tempdir().expect("root");
        let artifacts = tempfile::tempdir().expect("artifact root");
        let call_id = ToolCallId::new_v7();
        let executable_path = resolve_executable("bash").expect("bash executable");
        let executor = BashExecutor {
            tool_call_id: call_id,
            args: BashArgs {
                command: "printf 'ready\\n'; sleep 10".into(),
                timeout: 2_000,
            },
            cwd: crate::fs_cap::prepare_existing(Path::new("/"), root.path())
                .expect("prepared cwd"),
            executable: crate::fs_cap::prepare_existing(Path::new("/"), &executable_path)
                .expect("prepared executable"),
        };
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel(64);
        let progress = cookie_agent_engine::testing::capturing_progress_sink(
            progress_tx,
            OutputHub::new(call_id, 64 * 1024),
            artifacts.path().join("artifacts"),
            cookie_agent_protocol::ToolOutputDeclaration::Named {
                streams: vec!["stdout".into(), "stderr".into()],
            },
        )
        .await
        .unwrap();
        let execute = executor.execute_process(
            progress,
            tokio_util::sync::CancellationToken::new(),
            cookie_agent_runtime_api::DetachPoint::channel().0,
        );
        tokio::pin!(execute);
        let mut event_order = Vec::new();
        let mut progress_open = true;
        let error = loop {
            tokio::select! {
                progress = progress_rx.recv(), if progress_open => {
                    if let Some(progress) = progress {
                        if let Some(chunk) = progress.display.as_ref().and_then(DisplayDelta::append_text) {
                            event_order.push(("progress", chunk.to_owned()));
                        }
                    } else {
                        progress_open = false;
                    }
                }
                result = &mut execute => {
                    while let Ok(progress) = progress_rx.try_recv() {
                        if let Some(chunk) = progress.display.as_ref().and_then(DisplayDelta::append_text) {
                            event_order.push(("progress", chunk.to_owned()));
                        }
                    }
                    event_order.push(("terminal", String::new()));
                    break result.expect_err("bash must time out");
                }
            }
        };

        assert!(error.to_string().contains("bash timed out"), "{error}");
        assert_eq!(event_order.last().map(|event| event.0), Some("terminal"));
        assert!(
            event_order[..event_order.len() - 1]
                .iter()
                .any(|(kind, chunk)| *kind == "progress" && chunk.contains("ready"))
        );
    })
    .await
    .expect("bash timeout progress test exceeded 30 seconds");
}

/// The shell's own process ID, group, and session, as `ps` reads them.
#[cfg(unix)]
async fn shell_ids(has_terminal: bool) -> (String, String, String) {
    let mut command = tokio::process::Command::new("sh");
    command
        .args(["-c", "echo $$; ps -o pgid= -p $$; ps -o sid= -p $$"])
        .stdout(std::process::Stdio::piped());
    super::detach_from_terminal(&mut command, has_terminal);
    let output = command.output().await.expect("the shell runs");
    let text = String::from_utf8(output.stdout).expect("ids are text");
    let mut ids = text.split_whitespace().map(str::to_owned);
    (
        ids.next().expect("pid"),
        ids.next().expect("pgid"),
        ids.next().expect("sid"),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn without_a_terminal_a_command_leads_its_own_group() {
    let (pid, group, session) = shell_ids(false).await;
    assert_eq!(group, pid);
    assert_ne!(session, pid);
}

#[cfg(unix)]
#[tokio::test]
async fn with_a_terminal_a_command_leads_its_own_session() {
    let (pid, group, session) = shell_ids(true).await;
    assert_eq!(group, pid);
    assert_eq!(session, pid);
}

#[tokio::test]
async fn killing_prepared_process_group_removes_descendants() {
    let root = tempfile::tempdir().expect("root");
    let pid_file = root.path().join("pid");
    let shell =
        resolve_executable_in_path("bash", std::ffi::OsStr::new("/usr/local/bin:/usr/bin:/bin"))
            .expect("shell");
    let mut command = tokio::process::Command::new(shell);
    command
        .arg("-c")
        .arg(format!(
            "sleep 30 & echo $! > '{}'; wait",
            pid_file.display()
        ))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let child = command.spawn().expect("spawn group");
    let process_group = i32::try_from(child.id().expect("pid")).expect("pid fits");
    let mut grouped = super::ProcessGroupChild {
        child: Some(child),
        process_group,
        complete: false,
        scope: None,
    };
    for _ in 0..100 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let descendant: i32 = fs::read_to_string(&pid_file)
        .expect("descendant pid")
        .trim()
        .parse()
        .expect("numeric pid");
    grouped.kill_and_reap().await;
    for _ in 0..100 {
        let alive = unsafe { libc::kill(descendant, 0) == 0 };
        if !alive {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("descendant process survived process-group cancellation");
}

/// Where a systemd user manager answers, a `bash` call runs its pinned
/// shell in a scope of its own under the jobs slice. Its process group dies
/// with the call as before, and a job it detached with `setsid` keeps
/// running, in the scope (job scopes spec, D1).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_bash_call_runs_in_its_own_scope_and_a_detached_job_outlives_it() {
    use cookie_agent_runtime_api::process_scope;
    process_scope::configure(Some(
        &cookie_agent_runtime_api::protocol::ProcessSettings::default(),
    ));
    if process_scope::launch(process_scope::ScopeKind::Bash, "true", [""; 0])
        .scope()
        .is_none()
    {
        eprintln!("systemd-run --user --scope does not work here; skipping");
        return;
    }
    let root = tempfile::tempdir().expect("root");
    let artifacts = tempfile::tempdir().expect("artifacts");
    let prepared = prepare(
        root.path(),
        "cat /proc/self/cgroup > cgroup; readlink /proc/$$/exe > shell; \
         setsid sleep 30 >/dev/null 2>&1 & echo $! > detached; \
         sleep 30 >/dev/null 2>&1 & echo $! > grouped; sleep 0.2",
    )
    .await;
    let context = cookie_agent_engine::testing::tool_execution_context(
        artifacts.path().join("artifacts"),
        crate::test_turn_context(),
    )
    .expect("context");
    // The harness refuses streamed results once the command has ended; the
    // files it wrote are what this checks.
    let _ = prepared.execute_for_test(context).await;
    let read = |name: &str| fs::read_to_string(root.path().join(name)).expect(name);
    let cgroup = read("cgroup");
    assert!(
        cgroup.contains(&format!(
            "/{}/cookie-bash-{}-",
            process_scope::JOBS_SLICE,
            std::process::id()
        )),
        "{cgroup}"
    );
    assert!(read("shell").trim_end().ends_with("bash"));
    let pid = |name: &str| -> i32 { read(name).trim().parse().expect("pid") };
    let (detached, grouped) = (pid("detached"), pid("grouped"));
    let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
    for _ in 0..100 {
        if !alive(grouped) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let survived = alive(detached);
    unsafe {
        libc::kill(detached, libc::SIGKILL);
        libc::kill(grouped, libc::SIGKILL);
    }
    assert!(!alive(grouped), "the call's process group outlived it");
    assert!(survived, "the detached job died with the call");
}

async fn prepare_arguments(
    root: &Path,
    arguments: serde_json::Value,
) -> Result<cookie_agent_runtime_api::PreparedTool, ToolError> {
    BashTool::new(&crate::test_workspace(root))
        .prepare(
            ToolPreparationContext {
                session: SessionId::new_v7(),
                run: RunId::new_v7(),
                origin: crate::test_coding_origin(root),
                turn_context: crate::test_turn_context(),
            },
            ToolCall {
                id: ToolCallId::new_v7(),
                name: "bash".into(),
                arguments,
            },
        )
        .await
}

#[tokio::test]
async fn a_timeout_below_zero_is_no_timeout() {
    let root = tempfile::tempdir().unwrap();
    for timeout in [0, -1, -120_000] {
        let prepared = prepare_arguments(
            root.path(),
            serde_json::json!({"command": "sleep 1", "timeout": timeout}),
        )
        .await
        .expect("prepare");
        assert_eq!(
            prepared.normalized_arguments(),
            &serde_json::json!({"command": "sleep 1", "timeout": 0}),
            "{timeout}"
        );
    }
}

#[tokio::test]
async fn bash_reaches_its_detach_point_once_the_command_runs() {
    let root = tempfile::tempdir().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let prepared = prepare_arguments(root.path(), serde_json::json!({"command":"sleep 0.2"}))
        .await
        .expect("prepare");
    let (detach, mut watch) = cookie_agent_runtime_api::DetachPoint::channel();
    let mut context = cookie_agent_engine::testing::tool_execution_context(
        artifacts.path().join("artifacts"),
        crate::test_turn_context(),
    )
    .unwrap();
    let (sender, _receiver) = tokio::sync::mpsc::channel(128);
    context.progress = cookie_agent_engine::testing::capturing_progress_sink(
        sender,
        OutputHub::new(ToolCallId::new_v7(), 64 * 1024),
        artifacts.path().join("streams"),
        cookie_agent_protocol::ToolOutputDeclaration::Named {
            streams: vec!["stdout".into(), "stderr".into()],
        },
    )
    .await
    .unwrap();
    context.detach = detach;
    let executor = prepared.executor().lock().await.take().expect("executor");
    let (completion, detachable) = tokio::join!(executor.execute(context), async {
        tokio::time::timeout(std::time::Duration::from_secs(5), watch.reached())
            .await
            .expect("bash reaches its detach point")
    });
    completion.expect("bash completes");
    let note = detachable.note.expect("bash names its process");
    assert!(note.starts_with("Process "), "{note}");
}

#[tokio::test]
async fn zero_timeout_never_times_out() {
    use cookie_agent_runtime_api::PreparedExecutor;
    let root = tempfile::tempdir().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let call_id = ToolCallId::new_v7();
    let executable = resolve_executable("bash").unwrap();
    let executor = BashExecutor {
        tool_call_id: call_id,
        args: BashArgs {
            command: "sleep 0.2; exit 3".into(),
            timeout: 0,
        },
        cwd: crate::fs_cap::prepare_existing(Path::new("/"), root.path()).unwrap(),
        executable: crate::fs_cap::prepare_existing(Path::new("/"), &executable).unwrap(),
    };
    let (sender, _receiver) = tokio::sync::mpsc::channel(128);
    let mut context = cookie_agent_engine::testing::tool_execution_context(
        artifacts.path().join("artifacts"),
        crate::test_turn_context(),
    )
    .unwrap();
    context.progress = cookie_agent_engine::testing::capturing_progress_sink(
        sender,
        OutputHub::new(call_id, 64 * 1024),
        artifacts.path().join("streams"),
        cookie_agent_protocol::ToolOutputDeclaration::Named {
            streams: vec!["stdout".into(), "stderr".into()],
        },
    )
    .await
    .unwrap();
    let completion = Box::new(executor).execute(context).await.unwrap();
    assert_eq!(completion.result.metadata["status"], 3);
}

#[test]
fn bash_refuses_arguments_it_does_not_take() {
    crate::parse_args::<super::BashArgs>(
        "bash",
        serde_json::json!({"command": "ls", "cwd": "/tmp"}),
    )
    .expect_err("an unknown argument");
}
