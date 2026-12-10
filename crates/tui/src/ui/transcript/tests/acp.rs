//! ACP agents in the TUI (`docs/site/specs/acp-agents.md` section 13,
//! phase 4): runtime agents in the agent picker, the agent's commands in
//! the palette, its options in `/options`, the plan, and its tool calls.

use crate::ui::transcript::*;

use cookie_agent_protocol::{
    AcpCommand, AcpConfigOption, AcpConfigValue, AgentRuntime, DisplayBlock, Open, PlanEntry,
    PlanEntryPriority, PlanEntryStatus, RuntimeId, SessionTree, ToolHint, ToolSource,
};

use crate::markdown::PlainHighlighter;
use crate::ui::app::*;

use super::support::*;

pub(super) fn acp_descriptor(
    id: &str,
    runtime: &str,
    available: bool,
) -> cookie_agent_protocol::AgentDescriptor {
    let mut agent = descriptor(id, available);
    // Its document is on; whether it can run is its runtime's.
    agent.enabled = true;
    agent.mode = cookie_agent_protocol::AgentMode::All;
    agent.resolved_fallback = vec![cookie_agent_protocol::acp_model_selection(&agent.id)];
    agent.runtime = Some(AgentRuntime {
        runtime_id: RuntimeId::new(runtime).unwrap(),
        agent: agent.id.clone(),
        available,
        options: Vec::new(),
        input_media: Vec::new(),
    });
    agent.runtimes = agent.runtime.iter().cloned().collect();
    agent
}

/// An app viewing root session `session`, whose ACP agent offers commands
/// and a mode option.
pub(super) async fn acp_session_app() -> (App, SessionId) {
    let mut app = test_app().await;
    app.agents = vec![
        descriptor("primary", true),
        acp_descriptor("claude", "local", true),
        acp_descriptor("codex", "lab", false),
    ];
    app.models = vec![model_descriptor()];
    let agent = AgentId::new("claude").unwrap();
    app.draft = Some(cookie_agent_protocol::RunSelection {
        model: cookie_agent_protocol::acp_model_selection(&agent),
        agent: agent.clone(),
        preset: None,
        acp_runtime: None,
    });
    let session = SessionId::new_v7();
    app.selected = Some(session);
    app.tree_root = Some(session);
    app.tree = Some(SessionTree {
        session: session_meta(session),
        children: Vec::new(),
    });
    let state = app.store.sessions.entry(session).or_default();
    state.runtime_attachments = local_workspace_attachments();
    state.acp.agent = Some(agent);
    state.acp.runtime_id = Some(RuntimeId::new("local").unwrap());
    state.acp.commands = vec![
        AcpCommand {
            name: "review".into(),
            description: "Review the changes".into(),
            input_hint: Some("what to review".into()),
        },
        AcpCommand {
            name: "context".into(),
            description: "Show the context".into(),
            input_hint: None,
        },
    ];
    state.acp.options = vec![AcpConfigOption {
        id: "mode".into(),
        name: "Mode".into(),
        kind: Default::default(),
        description: None,
        category: Some("mode".into()),
        current_value: "auto".into(),
        values: ["auto", "plan"]
            .into_iter()
            .map(|value| AcpConfigValue {
                value: value.into(),
                name: value.to_uppercase(),
                description: None,
            })
            .collect(),
    }];
    (app, session)
}

#[tokio::test]
async fn acp_agents_show_where_they_run_and_ones_that_cannot_run_cannot_be_picked() {
    let (mut app, _) = acp_session_app().await;
    app.draft = app.default_draft_selection();
    app.open_selection_modal(Modal::Agents);
    assert_eq!(app.modal, Modal::Agents);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("claude [on local]"), "{rendered}");
    // No runtime this session attaches offers it, and the one that does
    // cannot run it now.
    assert!(rendered.contains("codex [needs one of lab"), "{rendered}");
    let ids = app
        .filtered_agent_picker_candidates()
        .iter()
        .map(|agent| agent.id.to_string())
        .collect::<Vec<_>>();
    let away = ids.iter().position(|id| id == "codex").unwrap();
    app.choose_picker_entry(away).await;
    assert!(app.status.starts_with("`codex` needs"), "{}", app.status);
    assert_eq!(app.modal, Modal::Agents);
    assert_eq!(app.draft.as_ref().unwrap().agent.as_str(), "primary");

    // An available one runs its synthetic model, which no model picker
    // lists: its model is one of its options.
    let local = ids.iter().position(|id| id == "claude").unwrap();
    app.choose_picker_entry(local).await;
    let draft = app.draft.clone().expect("draft");
    assert_eq!(draft.agent.as_str(), "claude");
    assert_eq!(draft.model.model.as_str(), "acp/claude");
    app.revalidate_draft();
    assert_eq!(
        app.draft.as_ref().unwrap().model.model.as_str(),
        "acp/claude"
    );
    app.open_selection_modal(Modal::Models);
    assert_eq!(app.modal, Modal::AgentOptions);
}

#[tokio::test]
async fn the_agents_commands_are_in_the_palette_and_send_as_prompts() {
    let (mut app, session) = acp_session_app().await;
    app.open_command_palette();
    type_input(&mut app, "rev").await;
    let labels = app.palette_list_labels();
    assert!(
        labels
            .iter()
            .any(|label| label == "/review what to review — Review the changes"),
        "{labels:?}"
    );
    // Marked as the agent's.
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains(" agent  /review"), "{rendered}");
    // A command that takes input asks for it.
    let index = labels
        .iter()
        .position(|label| label.starts_with("/review"))
        .unwrap();
    app.activate_palette_row(index).await;
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(
        rendered.contains("/review (the agent's command)"),
        "{rendered}"
    );
    assert!(rendered.contains("Input: what to review"), "{rendered}");
    // One that names no input still asks for some, which may be left out.
    app.close_command_palette();
    app.open_command_palette();
    type_input(&mut app, "context").await;
    let index = app
        .palette_list_labels()
        .iter()
        .position(|label| label.starts_with("/context"))
        .unwrap();
    app.activate_palette_row(index).await;
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(
        rendered.contains("/context (the agent's command)"),
        "{rendered}"
    );
    assert!(rendered.contains("Input (optional)"), "{rendered}");
    assert_eq!(
        crate::ui::app::agent_command_prompt_for_test("review", " the parser "),
        "/review the parser"
    );
    assert_eq!(
        crate::ui::app::agent_command_prompt_for_test("context", ""),
        "/context"
    );
    // Cookie's compact and goal give way to the agent's own.
    app.close_command_palette();
    let has = |app: &App, prefix: &str| {
        app.palette_list_labels()
            .iter()
            .any(|label| label.starts_with(prefix))
    };
    app.open_command_palette();
    type_input(&mut app, "goal").await;
    assert!(has(&app, "/goal"), "cookie's goal while the agent has none");
    app.close_command_palette();
    app.store
        .sessions
        .get_mut(&session)
        .unwrap()
        .acp
        .commands
        .extend(["compact", "goal"].map(|name| AcpCommand {
            name: name.into(),
            description: String::new(),
            input_hint: None,
        }));
    for name in ["goal", "compact"] {
        app.open_command_palette();
        type_input(&mut app, name).await;
        let labels = app.palette_list_labels();
        assert_eq!(
            labels
                .iter()
                .filter(|label| label.starts_with(&format!("/{name}")))
                .count(),
            1,
            "{labels:?}"
        );
        let rendered = rendered_frame(&mut app, 100, 30);
        assert!(rendered.contains(&format!(" agent  /{name}")), "{rendered}");
        app.close_command_palette();
    }
    // Another session's agent offers nothing here.
    app.selected = Some(SessionId::new_v7());
    app.tree_root = app.selected;
    app.open_command_palette();
    type_input(&mut app, "rev").await;
    assert!(
        !app.palette_list_labels()
            .iter()
            .any(|label| label.starts_with("/review"))
    );
}

#[tokio::test]
async fn the_command_palette_follows_the_selected_agent_before_another_turn() {
    let (mut app, session) = acp_session_app().await;
    app.store
        .sessions
        .get_mut(&session)
        .unwrap()
        .acp
        .commands
        .push(AcpCommand {
            name: "compact".into(),
            description: String::new(),
            input_hint: None,
        });
    let native_compact = |app: &App| {
        app.palette_commands()
            .iter()
            .any(|row| row.name == "compact")
    };
    let acp_compact = |app: &App| {
        app.palette_agent_commands()
            .iter()
            .any(|row| row.name == "compact")
    };
    app.open_command_palette();
    assert!(acp_compact(&app));
    assert!(!native_compact(&app));

    app.set_draft_agent(AgentId::new("primary").unwrap());
    assert!(app.palette_agent_commands().is_empty());
    assert!(native_compact(&app));
    assert!(
        !app.palette_commands()
            .iter()
            .any(|row| row.name == "options")
    );

    app.set_draft_agent(AgentId::new("claude").unwrap());
    assert!(acp_compact(&app));
    assert!(!native_compact(&app));
}

#[tokio::test]
async fn options_lists_the_agents_options_and_sets_one() {
    let (mut app, session) = acp_session_app().await;
    let (client, recorded, incoming_guard) = live_recording_client();
    app.client = client;
    run_palette_command(&mut app, "options").await;
    assert_eq!(app.modal, Modal::AgentOptions);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Agent options — claude"), "{rendered}");
    assert!(rendered.contains("Mode: AUTO"), "{rendered}");
    app.choose_picker_entry(0).await;
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("AUTO (current)"), "{rendered}");
    app.choose_picker_entry(1).await;
    assert_eq!(app.modal, Modal::None);
    wait_for_method(&recorded, "session.agent_option.set", 1).await;
    let params = last_request_params(&recorded, "session.agent_option.set");
    assert_eq!(params["session"], session.to_string());
    assert_eq!(params["option_id"], "mode");
    assert_eq!(params["value"], "plan");
    drop(incoming_guard);
}

#[test]
fn a_plan_renders_as_a_checklist_with_statuses() {
    let entries = vec![
        PlanEntry {
            content: "Read the file".into(),
            status: PlanEntryStatus::Completed,
            priority: None,
        },
        PlanEntry {
            content: "Edit the file".into(),
            status: PlanEntryStatus::InProgress,
            priority: Some(PlanEntryPriority::High),
        },
        PlanEntry {
            content: "Run the tests".into(),
            status: PlanEntryStatus::Pending,
            priority: Some(PlanEntryPriority::Low),
        },
    ];
    let mut state = SessionState::default();
    state.transcript.push(TranscriptItem::Plan {
        id: 1,
        version: 0,
        run: None,
        entries: entries.clone(),
    });
    let text = snapshot_lines(
        &transcript_layout_with(&state, None, 60, &Theme::default(), &PlainHighlighter).lines,
    );
    for line in [
        "◇─ Plan",
        "│ [x] Read the file",
        "│ [~] Edit the file · high",
        "│ [ ] Run the tests · low",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    // The same checklist inside a tool's display.
    let state = display_tool_state(
        hinted_presentation("Probe", ToolHint::GENERIC, None),
        ToolStatus::Completed,
        vec![DisplayBlock::Plan { entries }],
    );
    let call_id = read_tool_id(&state);
    let expanded = HashSet::from([BlockId::Tool(call_id)]);
    let text = snapshot_lines(
        &transcript_layout_with(
            &state,
            Some(&expanded),
            60,
            &Theme::default(),
            &PlainHighlighter,
        )
        .lines,
    );
    assert!(text.contains("[~] Edit the file · high"), "{text}");
}

#[test]
fn an_acp_agents_tool_call_reads_as_cookies_own() {
    let mut presentation = hinted_presentation("Read notes.txt", ToolHint::FILE_READ, None);
    presentation.tool.source = Some(Open::Known(ToolSource::Acp {
        agent: AgentId::new("claude").unwrap(),
        runtime_id: RuntimeId::new("local").unwrap(),
    }));
    let state = display_tool_state(presentation, ToolStatus::Completed, Vec::new());
    let text = snapshot_lines(
        &transcript_layout_with(&state, None, 80, &Theme::default(), &PlainHighlighter).lines,
    );
    // Its block's header names the agent; the call reads as cookie's own.
    assert!(text.contains("Read notes.txt"), "{text}");
    assert!(!text.contains("claude on local"), "{text}");
}

#[test]
fn a_notice_and_a_steered_message_render() {
    let mut state = SessionState::default();
    state.transcript.push(TranscriptItem::User {
        id: 1,
        version: 0,
        markdown: crate::markdown::MarkdownDocument::new("look at notes.txt".into()).finished(),
        seq: 7,
    });
    state.acp.steered.insert(7);
    state.transcript.push(TranscriptItem::AcpNotice {
        id: 2,
        version: 0,
        notice: cookie_agent_protocol::AcpNotice {
            severity: cookie_agent_protocol::AcpNoticeSeverity::Info,
            title: "The agent compacted its conversation".into(),
            description: Some("We read notes.txt.".into()),
        },
    });
    let text = snapshot_lines(
        &transcript_layout_with(&state, None, 60, &Theme::default(), &PlainHighlighter).lines,
    );
    // A message steered into the agent's turn is an ordinary user message.
    assert!(!text.contains("steered into"), "{text}");
    for line in [
        "│ look at notes.txt",
        "◇─ Notice",
        "│ The agent compacted its conversation",
        "│ We read notes.txt.",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
}

#[test]
fn an_ended_background_command_folds_to_its_command_and_opens_to_how_it_ran() {
    let at = |seconds| jiff::Timestamp::new(seconds, 0).unwrap();
    let mut state = SessionState::default();
    state.transcript.push(TranscriptItem::AgentBackgroundEnded {
        id: 1,
        seq: 9,
        ended_at: at(75),
        ended: cookie_agent_protocol::AcpBackgroundEnded {
            tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            tool: "Bash".into(),
            display: Some("cargo test --workspace".into()),
            started_at: at(10),
            exit_code: Some(1),
            signal: None,
            dropped: None,
        },
    });
    // Something started after it, so it does not settle.
    state.reply_boundaries.insert(10);
    let render = |expanded: &HashSet<BlockId>| {
        snapshot_lines(
            &transcript_layout_with(
                &state,
                Some(expanded),
                80,
                &Theme::default(),
                &PlainHighlighter,
            )
            .lines,
        )
    };
    let folded = render(&HashSet::new());
    assert!(
        folded.contains("◇ ▸ Background: cargo test --workspace ended"),
        "{folded}"
    );
    assert!(!folded.contains("exit code"), "{folded}");
    let opened = render(&HashSet::from([BlockId::AgentBackgroundEnded(9)]));
    for line in [
        "◇ ▾ Background: cargo test --workspace ended",
        "· the agent's Bash call · ran in the background for 1m 5s · exit code 1",
        "· cargo test --workspace",
    ] {
        assert!(opened.contains(line), "{line}\n{opened}");
    }
}

/// The cached layout says a command settles only while it does: the row
/// draws again when that ends, with nothing else in the session changing.
#[test]
fn a_settling_background_command_draws_again_when_it_stops_settling() {
    let at = |seconds| jiff::Timestamp::new(seconds, 0).unwrap();
    let mut state = SessionState::default();
    state.transcript.push(TranscriptItem::AgentBackgroundEnded {
        id: 1,
        seq: 9,
        ended_at: at(1000),
        ended: cookie_agent_protocol::AcpBackgroundEnded {
            tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            tool: "Bash".into(),
            // Long enough to be cut off: the state still shows.
            display: Some("cargo test ".repeat(40)),
            started_at: at(10),
            exit_code: None,
            signal: None,
            dropped: None,
        },
    });
    let session = SessionId::new_v7();
    let mut cache = LayoutCache::default();
    let mut lines_at = |now| {
        ensure_cached_transcript_layout_in(
            &mut cache,
            session,
            &state,
            None,
            None,
            80,
            &Theme::default(),
            &PlainHighlighter,
            TranscriptView {
                now,
                ..TranscriptView::full(crate::state::EventLevel::Info)
            },
            0,
            &ModelDisplayNames::default(),
            None,
        );
        snapshot_lines(&cache.layout.lines.to_vec())
    };
    let window = i64::try_from(cookie_agent_protocol::ACP_BACKGROUND_SETTLE.as_secs()).unwrap();
    let settling = lines_at(at(1000));
    assert_ne!(settling, lines_at(at(1000 + window)));
    assert_eq!(settling, lines_at(at(1000)));
}

#[tokio::test]
async fn the_status_line_shows_the_agents_context_of_its_own_window() {
    let (mut app, session) = acp_session_app().await;
    app.draft = Some(cookie_agent_protocol::RunSelection {
        agent: AgentId::new("claude").unwrap(),
        model: cookie_agent_protocol::acp_model_selection(&AgentId::new("claude").unwrap()),
        preset: None,
        acp_runtime: None,
    });
    let state = app.store.sessions.get_mut(&session).unwrap();
    state.context_tokens = Some(30_000);
    state.context_window = Some(120_000);
    let bar = rendered_row(&mut app, 100, 24, 23);
    assert!(bar.contains("ctx 30.0K (25%)"), "{bar}");
}

#[tokio::test]
async fn options_toggles_a_boolean_option_in_place() {
    let (mut app, session) = acp_session_app().await;
    app.store
        .sessions
        .get_mut(&session)
        .unwrap()
        .acp
        .options
        .push(AcpConfigOption {
            id: "fast".into(),
            name: "Fast mode".into(),
            kind: cookie_agent_protocol::AcpConfigOptionKind::Boolean,
            description: None,
            category: Some("model_config".into()),
            current_value: "false".into(),
            values: [("true", "On"), ("false", "Off")]
                .into_iter()
                .map(|(value, name)| AcpConfigValue {
                    value: value.into(),
                    name: name.into(),
                    description: None,
                })
                .collect(),
        });
    let (client, recorded, incoming_guard) = live_recording_client();
    app.client = client;
    run_palette_command(&mut app, "options").await;
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(
        rendered.contains("Fast mode: Off") && !rendered.contains("model_config"),
        "{rendered}"
    );
    app.choose_picker_entry(1).await;
    // No values step: the toggle is sent, and the options stay open.
    assert_eq!(app.modal, Modal::AgentOptions);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Agent options — claude"), "{rendered}");
    wait_for_method(&recorded, "session.agent_option.set", 1).await;
    let params = last_request_params(&recorded, "session.agent_option.set");
    assert_eq!(params["option_id"], "fast");
    assert_eq!(params["value"], "true");
    drop(incoming_guard);
}

#[tokio::test]
async fn an_agent_several_runtimes_offer_has_a_picker_row_for_each() {
    let (mut app, session) = acp_session_app().await;
    // `claude` is offered by `local` and `lab` too.
    let lab = RuntimeId::new("lab").unwrap();
    for agent in &mut app.agents {
        if agent.id.as_str() == "claude" {
            let mut offer = agent.runtimes[0].clone();
            offer.runtime_id = lab.clone();
            agent.runtimes.push(offer);
            agent.runtime = None;
        }
    }
    app.draft = app.default_draft_selection();
    app.set_draft_agent(AgentId::new("claude").unwrap());
    // The title names where it runs, and the picker lists it once for each
    // runtime.
    assert_eq!(app.runs_on_label(), Some(RuntimeId::new("local").unwrap()));
    let rows = app
        .filtered_agent_choices()
        .iter()
        .filter(|choice| choice.agent.id.as_str() == "claude")
        .map(|choice| choice.runtime.clone())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let index_of = |app: &App, runtime: &RuntimeId| {
        app.filtered_agent_choices()
            .iter()
            .position(|choice| {
                choice.agent.id.as_str() == "claude" && choice.runtime.as_ref() == Some(runtime)
            })
            .unwrap()
    };
    // The viewed session started it on `local`: the `lab` row is refused.
    app.open_selection_modal(Modal::Agents);
    let index = index_of(&app, &lab);
    app.choose_picker_entry(index).await;
    assert_eq!(app.runs_on_label(), Some(RuntimeId::new("local").unwrap()));
    assert!(app.status.contains("start a new session"), "{}", app.status);
    // A session that has not started it takes the row's runtime.
    let state = app.store.sessions.get_mut(&session).unwrap();
    state.acp.agent = None;
    state.acp.runtime_id = None;
    app.open_selection_modal(Modal::Agents);
    let index = index_of(&app, &lab);
    app.choose_picker_entry(index).await;
    assert_eq!(app.modal, Modal::None);
    assert_eq!(app.draft.as_ref().unwrap().acp_runtime, Some(lab.clone()));
    assert_eq!(app.runs_on_label(), Some(lab));
}
