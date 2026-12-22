use crate::ui::transcript::*;

use cookie_agent_protocol::{
    EventPayload, ModelSelection, RunId, RunSelection, SessionId, SessionStatus, SessionTree,
    StoredEvent,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use jiff::Timestamp;

use crate::theme::{ColorLevel, ThemeKind};

use crate::ui::app::*;

use crate::ui::slash::SlashCommand;

use super::support::*;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl_p() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)
}

fn palette_search(app: &App) -> Option<&str> {
    app.palette.as_ref().map(|palette| palette.search.as_str())
}

#[tokio::test]
async fn palette_owns_its_search_and_never_touches_the_draft() {
    let mut app = test_app().await;
    type_input(&mut app, "half-written").await;

    app.handle_key(ctrl_p()).await;
    assert!(app.command_palette_visible());
    type_input(&mut app, "qu").await;
    assert_eq!(palette_search(&app), Some("qu"));
    assert_eq!(app.input.as_str(), "half-written");
    assert!(
        app.palette_labels_for_test()
            .iter()
            .any(|label| label.starts_with("/quit"))
    );
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Commands"), "{rendered}");
    assert!(rendered.contains("qu"), "{rendered}");

    app.handle_key(key(KeyCode::Esc)).await;
    assert!(!app.command_palette_visible());
    assert_eq!(app.input.as_str(), "half-written");
    assert!(!app.should_quit);
}

#[tokio::test]
async fn slash_opens_the_palette_only_on_an_empty_draft() {
    let mut app = test_app().await;
    app.handle_key(key(KeyCode::Char('/'))).await;
    assert!(app.command_palette_visible());
    assert_eq!(app.input.as_str(), "");
    assert_eq!(palette_search(&app), Some(""));

    // `/` in the empty search is the literal-slash escape hatch.
    app.handle_key(key(KeyCode::Char('/'))).await;
    assert!(!app.command_palette_visible());
    assert_eq!(app.input.as_str(), "/");
    type_input(&mut app, "quit").await;
    assert!(!app.command_palette_visible());
    assert_eq!(app.input.as_str(), "/quit");

    // Mid-draft slashes are just text.
    let mut paths = test_app().await;
    type_input(&mut paths, "src/ui/app.rs").await;
    assert!(!paths.command_palette_visible());
    assert_eq!(paths.input.as_str(), "src/ui/app.rs");
}

#[tokio::test]
async fn composer_text_beginning_with_slash_is_a_prompt_not_a_command() {
    let mut app = test_app().await;
    app.submit_text_for_test("/quit").await;
    assert!(!app.should_quit);
    app.submit_text_for_test("/sessions").await;
    assert_eq!(app.modal, Modal::None);
}

#[tokio::test]
async fn pastes_go_to_the_open_palette_as_one_line() {
    let mut app = test_app().await;
    type_input(&mut app, "draft").await;
    app.handle_key(ctrl_p()).await;
    app.handle_paste("ses\nsions");
    assert_eq!(palette_search(&app), Some("ses sions"));
    assert_eq!(app.input.as_str(), "draft");
}

/// The `/agent-panel` modes the palette offers, in registry order.
fn agent_panel_entries(app: &mut App) -> Vec<String> {
    app.open_command_palette();
    let labels = app.palette_labels_for_test();
    app.close_command_palette();
    labels
        .iter()
        .filter_map(|label| label.strip_prefix("/agent-panel "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn manual_agent_panel_override_wins_and_commands_are_context_sensitive() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let first = SessionId::new_v7();
    let second = SessionId::new_v7();
    let mut first_meta = delegated_meta(first, root, "worker");
    first_meta.status = SessionStatus::Running;
    app.selected = Some(root);
    app.tree_root = Some(root);
    app.tree = Some(SessionTree {
        session: session_meta(root),
        children: vec![SessionTree {
            session: first_meta,
            children: Vec::new(),
        }],
    });

    let auto = frame_rows(&mut app, 80, 24);
    assert!(auto.iter().any(|row| row.contains("Agents")));
    let visible_conversation_y = app.hit_map.conversation.expect("conversation").y;
    // The palette offers every mode except the current one.
    assert_eq!(agent_panel_entries(&mut app), ["show", "hide"]);

    app.run_command(SlashCommand::HideAgentPanel).await;
    let hidden = frame_rows(&mut app, 80, 24);
    assert!(!hidden.iter().any(|row| row.contains("Agents")));
    assert_eq!(app.hit_map.conversation.expect("conversation").y, 1);
    assert!(visible_conversation_y > 1);
    assert_eq!(agent_panel_entries(&mut app), ["show", "auto"]);

    let mut second_meta = delegated_meta(second, root, "reviewer");
    second_meta.status = SessionStatus::Running;
    app.tree.as_mut().expect("tree").children.push(SessionTree {
        session: second_meta,
        children: Vec::new(),
    });
    let hidden_with_new_delegation = frame_rows(&mut app, 80, 24);
    assert!(
        !hidden_with_new_delegation
            .iter()
            .any(|row| row.contains("Agents"))
    );

    app.run_command(SlashCommand::ShowAgentPanel).await;
    app.apply_status_patch(first, SessionStatus::Completed, 3);
    app.apply_status_patch(second, SessionStatus::Failed, 3);
    let shown_after_completion = frame_rows(&mut app, 80, 24);
    assert!(
        shown_after_completion
            .iter()
            .any(|row| row.contains("Agents"))
    );
    assert!(app.hit_map.conversation.expect("conversation").y > 1);
    assert_eq!(agent_panel_entries(&mut app), ["hide", "auto"]);

    // Back to auto: no live delegated agents, so the panel hides again.
    app.run_command(SlashCommand::AutoAgentPanel).await;
    let auto_after_completion = frame_rows(&mut app, 80, 24);
    assert!(
        !auto_after_completion
            .iter()
            .any(|row| row.contains("Agents"))
    );
    assert_eq!(agent_panel_entries(&mut app), ["show", "hide"]);
}

#[tokio::test]
async fn agent_panel_commands_latch_without_an_immediate_visibility_change() {
    let live_tree = |root: SessionId, child: SessionId| {
        let mut child_meta = delegated_meta(child, root, "worker");
        child_meta.status = SessionStatus::Running;
        SessionTree {
            session: session_meta(root),
            children: vec![SessionTree {
                session: child_meta,
                children: Vec::new(),
            }],
        }
    };

    let mut shown = test_app().await;
    let shown_root = SessionId::new_v7();
    let shown_child = SessionId::new_v7();
    shown.selected = Some(shown_root);
    shown.tree_root = Some(shown_root);
    shown.tree = Some(live_tree(shown_root, shown_child));
    assert!(
        frame_rows(&mut shown, 80, 24)
            .iter()
            .any(|row| row.contains("Agents"))
    );
    shown.run_command(SlashCommand::ShowAgentPanel).await;
    shown.apply_status_patch(shown_child, SessionStatus::Completed, 3);
    assert!(
        frame_rows(&mut shown, 80, 24)
            .iter()
            .any(|row| row.contains("Agents"))
    );

    let mut hidden = test_app().await;
    let hidden_root = SessionId::new_v7();
    let hidden_child = SessionId::new_v7();
    hidden.selected = Some(hidden_root);
    hidden.tree_root = Some(hidden_root);
    hidden.tree = Some(SessionTree {
        session: session_meta(hidden_root),
        children: Vec::new(),
    });
    assert!(
        !frame_rows(&mut hidden, 80, 24)
            .iter()
            .any(|row| row.contains("Agents"))
    );
    hidden.run_command(SlashCommand::HideAgentPanel).await;
    hidden.tree = Some(live_tree(hidden_root, hidden_child));
    assert!(
        !frame_rows(&mut hidden, 80, 24)
            .iter()
            .any(|row| row.contains("Agents"))
    );

    hidden.reroot_tree(hidden_root);
    hidden.tree = Some(live_tree(hidden_root, hidden_child));
    assert!(
        !frame_rows(&mut hidden, 80, 24)
            .iter()
            .any(|row| row.contains("Agents"))
    );

    let next_root = SessionId::new_v7();
    let next_child = SessionId::new_v7();
    hidden.reroot_tree(next_root);
    hidden.tree = Some(live_tree(next_root, next_child));
    assert!(
        frame_rows(&mut hidden, 80, 24)
            .iter()
            .any(|row| row.contains("Agents"))
    );
}

#[tokio::test]
async fn selected_session_visibility_changes_refresh_skills() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    assert!(app.store.apply_event(session_created(session, 1)));
    app.selected = Some(session);

    let permission_event = StoredEvent {
        engine_version: None,
        origin: None,
        session_id: session,
        run_id: None,
        seq: 2,
        timestamp: Timestamp::now(),
        payload: EventPayload::SessionPermissionOverlaySet {
            overlay: cookie_agent_protocol::SessionPermissionOverlay::empty(),
        },
    };
    app.refresh_skills_for_event_for_test(&permission_event);
    assert_eq!(app.skill_refresh_count_for_test(), 1);

    let run_event =
        run_started_with_suffix(session, 3, RunId::new_v7(), vec![resolved_model(None)]);
    app.refresh_skills_for_event_for_test(&run_event);
    assert_eq!(app.skill_refresh_count_for_test(), 2);
}

#[test]
fn newline_keys_insert_and_bare_enter_submits() {
    let newline = |key: KeyEvent| {
        matches!(
            (key.code, key.modifiers),
            (
                KeyCode::Enter,
                KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT
            ) | (KeyCode::Char('j'), KeyModifiers::CONTROL)
        )
    };
    assert!(newline(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)));
    assert!(newline(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
    assert!(newline(KeyEvent::new(
        KeyCode::Char('j'),
        KeyModifiers::CONTROL
    )));
    assert!(!newline(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
}

#[tokio::test]
async fn ctrl_p_opens_palette_plain_p_types_and_retired_commands_do_not_match() {
    let mut app = test_app().await;
    app.handle_key(ctrl_p()).await;
    assert_eq!(app.input.as_str(), "");
    assert!(app.command_palette_visible());
    for retired in [
        "approve", "block", "scroll", "stdin", "eof", "tree", "watch",
    ] {
        app.palette
            .as_mut()
            .expect("palette")
            .search
            .set_buffer(retired.into());
        assert!(app.palette_labels_for_test().is_empty(), "{retired}");
    }
    app.close_command_palette();

    app.handle_key(key(KeyCode::Char('p'))).await;
    assert_eq!(app.input.as_str(), "p");
    assert!(!app.command_palette_visible());
}

#[tokio::test]
async fn page_keys_scroll_conversation_by_viewport_height() {
    let mut app = test_app().await;
    app.hit_map.conversation = Some(Rect::new(0, 0, 80, 10));
    app.conversation_scroll.offset = 30;
    app.conversation_scroll.following = false;

    app.handle_input_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE))
        .await;
    assert_eq!(app.conversation_scroll.offset, 20);
    app.handle_input_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE))
        .await;
    assert_eq!(app.conversation_scroll.offset, 30);
}

#[tokio::test]
async fn chrome_stays_coherent_across_themes_and_tiny_terminals() {
    for theme in [
        Theme::default(),
        Theme::new(ThemeKind::Default, ColorLevel::None),
        Theme::new(ThemeKind::Dark, ColorLevel::Ansi16),
    ] {
        let mut app = test_app().await;
        let kind = theme.key();
        app.theme = theme;
        let session = SessionId::new_v7();
        assert!(app.store.apply_event(session_created(session, 1)));
        app.selected = Some(session);
        for (width, height) in [(100, 30), (40, 12), (20, 8)] {
            let rendered = rendered_frame(&mut app, width, height);
            // Every theme kind renders the same textual chrome: the
            // fresh-session guidance, the composer placeholder, and the
            // command hint. State never depends on color alone.
            if width >= 100 {
                assert!(
                    rendered.contains("Fresh session") && !rendered.contains("📜  ▸ system prompt"),
                    "{kind:?}: {rendered}"
                );
                assert!(rendered.contains("ctrl+p"), "{kind:?}: {rendered}");
            }
            if width >= 40 {
                assert!(rendered.contains("Type a message"), "{kind:?}: {rendered}");
            }
        }
        // A detached viewport announces itself in every theme.
        app.store
            .sessions
            .get_mut(&session)
            .expect("session")
            .transcript = (0..30)
            .map(|index| TranscriptItem::user(format!("message {index}")))
            .collect();
        let _ = rendered_frame(&mut app, 100, 30);
        app.conversation_scroll.top();
        let rendered = rendered_frame(&mut app, 100, 30);
        assert!(
            rendered.contains("↑ scrolled · ctrl+end: bottom"),
            "{kind:?}"
        );
    }
}

#[tokio::test]
async fn scroll_follow_state_is_loud_in_the_conversation_title() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    assert!(app.store.apply_event(session_created(session, 1)));
    // Enough top-level content to overflow the conversation viewport.
    app.store
        .sessions
        .get_mut(&session)
        .expect("session")
        .transcript = (0..30)
        .map(|index| TranscriptItem::user(format!("message {index}")))
        .collect();
    app.selected = Some(session);

    // Following: the title row carries no scroll warning.
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(!rendered.contains("ctrl+end: bottom"), "{rendered}");

    // Detached: the title row says so, with the truthful way back.
    app.conversation_scroll.top();
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(
        rendered.contains("↑ scrolled · ctrl+end: bottom"),
        "{rendered}"
    );

    // Paging down re-engages following at the exact bottom and clears
    // the warning.
    for _ in 0..10 {
        if app.conversation_scroll.following {
            break;
        }
        app.handle_input_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE))
            .await;
        let _ = rendered_frame(&mut app, 100, 30);
    }
    assert!(app.conversation_scroll.following);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(!rendered.contains("ctrl+end: bottom"), "{rendered}");
}

#[tokio::test]
async fn command_palette_no_matches_renders_empty_state_and_enter_stays_put() {
    let mut app = test_app().await;
    type_input(&mut app, "/definitely-not-a-command").await;
    assert!(app.command_palette_visible());

    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Commands"));
    assert!(rendered.contains("No matching commands"));
    assert!(app.hit_map.palette.is_some());
    assert!(app.hit_map.palette_rows.is_empty());

    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(app.input.as_str().is_empty());
    assert!(app.command_palette_visible());
    assert!(app.status.contains("no matching command"), "{}", app.status);
}

#[tokio::test]
async fn empty_agent_and_model_selectors_are_truthful_and_safe() {
    let mut agents = test_app().await;
    agents.agents.clear();
    run_palette_command(&mut agents, "new").await;
    assert_eq!(agents.modal, Modal::Agents);
    let rendered = rendered_frame(&mut agents, 100, 30);
    assert!(rendered.contains("No root-runnable agents are available."));
    assert!(!rendered.contains("Backspace or Ctrl-U clears the filter"));
    assert!(agents.hit_map.picker_rows.is_empty());
    agents
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(agents.modal, Modal::Agents);
    agents
        .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(agents.modal, Modal::None);

    let mut models = test_app().await;
    models.agents = vec![descriptor("primary", true)];
    models.models.clear();
    models.draft = Some(RunSelection {
        agent: agent_id(),
        model: ModelSelection {
            model: model_key(),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    });
    rendered_frame(&mut models, 100, 30);
    let model_hit = models
        .hit_map
        .title_segments
        .iter()
        .find(|hit| hit.segment == TitleSegment::Model)
        .copied()
        .expect("model title hit");
    models
        .handle_click(model_hit.rect.x, model_hit.rect.y)
        .await;
    assert_eq!(models.modal, Modal::Models);
    let rendered = rendered_frame(&mut models, 100, 30);
    assert!(rendered.contains("No models are available for this draft."));
    assert!(!rendered.contains("Backspace or Ctrl-U clears the filter"));
    assert!(models.hit_map.picker_rows.is_empty());
    models
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(models.modal, Modal::Models);
    models
        .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(models.modal, Modal::None);
}

#[tokio::test]
async fn preset_picker_updates_root_drafts_and_future_new_sessions() {
    let mut app = test_app().await;
    let session_id = SessionId::new_v7();
    app.sessions.push(session_meta(session_id));
    app.selected = Some(session_id);
    app.agents.extend([
        descriptor("reviewer", true),
        preset_descriptor("python", "primary"),
        preset_descriptor("python", "reviewer"),
        preset_descriptor("rust", "primary"),
    ]);

    app.run_command(SlashCommand::Preset).await;
    assert_eq!(app.modal, Modal::Presets);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("default (shared agents)"), "{rendered}");
    assert!(rendered.contains("python"));
    assert!(rendered.contains("rust"));
    app.choose_picker_entry(1).await;
    assert_eq!(app.selected_preset.as_deref(), Some("python"));
    assert_eq!(
        app.draft.as_ref().and_then(|draft| draft.preset.as_deref()),
        Some("python")
    );
    assert!(app.status.contains("Draft run preset"));
    app.cycle_agent(false);
    assert_eq!(
        app.draft.as_ref().map(|draft| draft.agent.as_str()),
        Some("reviewer")
    );

    app.run_command(SlashCommand::Preset).await;
    app.choose_picker_entry(2).await;
    assert_eq!(app.selected_preset.as_deref(), Some("rust"));
    assert_eq!(
        app.draft.as_ref().map(|draft| draft.agent.as_str()),
        Some("primary")
    );
    assert_eq!(
        app.draft.as_ref().and_then(|draft| draft.preset.as_deref()),
        Some("rust")
    );

    app.run_command(SlashCommand::Preset).await;
    app.choose_picker_entry(1).await;

    app.run_command(SlashCommand::New).await;
    assert!(app.new_session_draft.is_some());
    // The preset's default agent is settled: straight to the composer.
    assert_eq!(app.modal, Modal::None);
    assert_eq!(
        app.new_session_draft
            .as_ref()
            .and_then(|draft| draft.preset.as_deref()),
        Some("python")
    );
    app.run_command(SlashCommand::Preset).await;
    app.choose_picker_entry(2).await;
    assert_eq!(app.selected_preset.as_deref(), Some("rust"));
    assert_eq!(
        app.new_session_draft
            .as_ref()
            .and_then(|draft| draft.preset.as_deref()),
        Some("rust")
    );
    assert!(app.status.contains("preset rust"));
    assert!(!app.status.contains("preset python"));
    assert_eq!(
        app.draft.as_ref().and_then(|draft| draft.preset.as_deref()),
        Some("python")
    );
    assert_eq!(
        app.selectable_agents()
            .iter()
            .map(|agent| agent.id.as_str())
            .collect::<Vec<_>>(),
        ["primary", "reviewer"]
    );
    app.run_command(SlashCommand::Preset).await;
    app.choose_picker_entry(1).await;
    assert_eq!(app.selected_preset.as_deref(), Some("python"));
    app.cycle_agent(false);
    assert_eq!(
        app.new_session_draft
            .as_ref()
            .map(|draft| draft.agent.as_str()),
        Some("reviewer")
    );
    assert_eq!(
        app.new_session_draft
            .as_ref()
            .and_then(|draft| draft.preset.as_deref()),
        Some("python")
    );

    app.run_command(SlashCommand::New).await;
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert!(app.new_session_draft.is_none());
    let fresh = test_app().await;
    assert_eq!(fresh.selected_preset, None);
}

#[tokio::test]
async fn read_only_session_allows_starting_new_session_with_new_command() {
    let mut app = test_app().await;
    let session_id = SessionId::new_v7();
    app.sessions.push(session_meta(session_id));
    app.selected = Some(session_id);
    app.read_only_sessions
        .insert(session_id, crate::ui::app::ReadOnly::Foreign);

    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
        .await;
    assert!(app.input.as_str().is_empty());
    assert!(app.status.contains("input is disabled"));

    // Session-writing commands are hidden in a read-only snapshot.
    app.open_command_palette();
    let labels = app.palette_labels_for_test();
    for hidden in ["/goal", "/compact", "/cancel", "/skills", "/permissions"] {
        assert!(
            !labels.iter().any(|label| label.starts_with(hidden)),
            "{hidden}: {labels:?}"
        );
    }
    assert!(labels.iter().any(|label| label.starts_with("/sessions")));
    app.close_command_palette();

    type_input(&mut app, "/new").await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;

    assert!(
        app.input.as_str().is_empty(),
        "input={:?}, modal={:?}, status={:?}",
        app.input.as_str(),
        app.modal,
        app.status
    );
    assert!(app.new_session_draft.is_some());
    // One agent, or the default among several: straight to the composer.
    assert_eq!(app.modal, Modal::None);
}

#[tokio::test]
async fn every_immediate_command_dispatches_from_key_events_without_starting_a_run() {
    let cases = [
        ("quit", None),
        ("new", Some("new session")),
        ("preset", Some("Agent preset")),
        ("connect", Some("Connect provider")),
        ("sessions", Some("Sessions")),
        ("cancel", Some("no active run")),
        ("agent", Some("Agent")),
        ("exit", None),
        ("resume", Some("Sessions")),
    ];

    for (command, expected) in cases {
        let mut app = test_app().await;
        let (client, recorded, incoming_guard) = live_recording_client();
        app.client = client;
        run_palette_command(&mut app, command).await;
        assert!(!app.command_palette_visible(), "{command}");
        settle_recording().await;
        let rendered = rendered_frame(&mut app, 100, 30);
        assert!(!rendered.is_empty(), "{command}");
        if let Some(expected) = expected {
            assert!(rendered.contains(expected), "{command}: {rendered}");
        }
        assert_eq!(
            recorded_method_count(&recorded, "run.start"),
            0,
            "{command}"
        );
        drop(incoming_guard);
    }
}

#[tokio::test]
async fn command_palette_mouse_activation_uses_the_same_local_dispatch() {
    let mut app = test_app().await;
    let (client, recorded, incoming_guard) = live_recording_client();
    app.client = client;
    app.agents.clear();
    type_input(&mut app, "/ne").await;
    rendered_frame(&mut app, 100, 30);
    let row = app
        .hit_map
        .palette_rows
        .first()
        .copied()
        .expect("new palette row");
    app.handle_click(row.rect.x, row.rect.y).await;
    assert_eq!(app.modal, Modal::Agents);
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("No root-runnable agents are available."));
    settle_recording().await;
    assert_eq!(recorded_method_count(&recorded, "run.start"), 0);
    drop(incoming_guard);
}

#[tokio::test]
async fn rpc_slash_commands_issue_only_their_intended_methods() {
    let mut cancel = test_app().await;
    let (client, recorded, incoming_guard) = live_recording_client();
    cancel.client = client;
    let session = SessionId::new_v7();
    cancel.selected = Some(session);
    cancel.store.sessions.entry(session).or_default().active_run = Some(run_id());
    run_palette_command(&mut cancel, "cancel").await;
    wait_for_method(&recorded, "run.cancel", 1).await;
    assert_eq!(recorded_method_count(&recorded, "run.cancel"), 1);
    assert_eq!(recorded_method_count(&recorded, "run.start"), 0);
    drop(incoming_guard);

    for (hotkey, decision) in [
        (KeyCode::Char('y'), "approve_once"),
        (KeyCode::Char('A'), "approve_tree"),
        (KeyCode::Char('n'), "reject"),
        (KeyCode::Esc, "cancel"),
    ] {
        let mut app = test_app().await;
        let (client, recorded, incoming_guard) = live_recording_client();
        app.client = client;
        let mut approval = bash_approval_state();
        approval.constraints.allow_tree_grant = true;
        app.selected = Some(approval.session_id);
        app.store
            .sessions
            .entry(approval.session_id)
            .or_default()
            .approvals
            .push(approval);
        app.arm_approval_hotkeys_for_test();
        app.handle_key(key(hotkey)).await;
        wait_for_method(&recorded, "approval.respond", 1).await;
        assert_eq!(
            recorded_method_count(&recorded, "approval.respond"),
            1,
            "{decision}"
        );
        assert_eq!(
            last_request_params(&recorded, "approval.respond")["decision"],
            decision
        );
        assert_eq!(recorded_method_count(&recorded, "run.start"), 0);
        drop(incoming_guard);
    }
}

#[tokio::test]
async fn approval_hotkeys_wait_out_the_grace_and_the_panel_swallows_typing() {
    let mut app = test_app().await;
    let (client, recorded, incoming_guard) = live_recording_client();
    app.client = client;
    let approval = bash_approval_state();
    app.selected = Some(approval.session_id);
    app.store
        .sessions
        .entry(approval.session_id)
        .or_default()
        .approvals
        .push(approval);

    // Freshly shown: the first `y` only starts the grace.
    rendered_frame(&mut app, 100, 30);
    app.handle_key(key(KeyCode::Char('y'))).await;
    settle_recording().await;
    assert_eq!(recorded_method_count(&recorded, "approval.respond"), 0);
    assert!(app.status.contains("just appeared"), "{}", app.status);

    // Other typing never reaches the hidden composer, nor opens the palette.
    type_input(&mut app, "hello /").await;
    app.handle_paste("pasted");
    app.handle_key(ctrl_p()).await;
    assert_eq!(app.input.as_str(), "");
    assert!(!app.command_palette_visible());
    // `a` is not offered by this request, so it does nothing even armed.
    app.arm_approval_hotkeys_for_test();
    app.handle_key(key(KeyCode::Char('a'))).await;
    settle_recording().await;
    assert_eq!(recorded_method_count(&recorded, "approval.respond"), 0);

    app.handle_key(key(KeyCode::Char('y'))).await;
    wait_for_method(&recorded, "approval.respond", 1).await;
    assert_eq!(
        last_request_params(&recorded, "approval.respond")["decision"],
        "approve_once"
    );
    drop(incoming_guard);
}

#[tokio::test]
async fn approval_buttons_name_their_hotkeys() {
    let mut app = test_app().await;
    let mut approval = bash_approval_state();
    approval.constraints.allow_tree_grant = true;
    app.selected = Some(approval.session_id);
    app.store
        .sessions
        .entry(approval.session_id)
        .or_default()
        .approvals
        .push(approval);
    let rendered = rendered_frame(&mut app, 140, 40);
    for label in [
        "✓ Allow once y",
        "✓ Allow all a",
        "✗ Reject n",
        "⎋ Cancel esc",
    ] {
        assert!(rendered.contains(label), "{label}: {rendered}");
    }
}

#[tokio::test]
async fn events_step_lists_levels_marks_the_current_one_and_applies_the_choice() {
    let mut app = test_app().await;
    run_palette_command(&mut app, "events").await;
    let labels = app.palette_labels_for_test();
    assert_eq!(labels.len(), 4);
    let current = app.tui_config.minimum_event_level.name();
    assert!(
        labels.contains(&format!("{current} (current)")),
        "{labels:?}"
    );
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Event filter"), "{rendered}");

    // Esc steps back to the command list, a second Esc closes.
    app.handle_key(key(KeyCode::Esc)).await;
    assert!(
        app.palette
            .as_ref()
            .is_some_and(|palette| palette.steps.is_empty())
    );
    app.handle_key(key(KeyCode::Enter)).await;

    app.handle_key(key(KeyCode::Home)).await;
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Up)).await;
    }
    app.handle_key(key(KeyCode::Enter)).await;
    assert!(!app.command_palette_visible());
    assert_eq!(
        app.tui_config.minimum_event_level,
        crate::state::EventLevel::Debug
    );
    assert!(app.status.contains("diagnostic event filter: debug"));
}

#[tokio::test]
async fn compact_step_accepts_an_empty_focus() {
    let mut app = test_app().await;
    run_palette_command(&mut app, "compact").await;
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Compact"), "{rendered}");
    assert!(rendered.contains("enter: compact"), "{rendered}");
    app.handle_key(key(KeyCode::Enter)).await;
    assert!(!app.command_palette_visible());
}

#[tokio::test]
async fn new_session_draft_empties_the_conversation_until_cancelled() {
    let (mut app, session, _) = app_with_user_messages().await;
    let before = rendered_frame(&mut app, 80, 24);
    assert!(before.contains("second question"), "{before}");
    assert!(!app.hit_map.user_messages.is_empty());

    // The new session's composer shows a fresh session, not the one
    // selected behind the draft: no old messages, and none of their click
    // targets.
    app.run_command(SlashCommand::New).await;
    assert_eq!(app.modal, Modal::None);
    let drafting = rendered_frame(&mut app, 80, 24);
    assert!(!drafting.contains("question"), "{drafting}");
    assert!(app.hit_map.user_messages.is_empty());
    // The draft stays, and so does the fresh session.
    assert!(app.new_session_draft.is_some());
    let picked = rendered_frame(&mut app, 80, 24);
    assert!(picked.contains("Fresh session"), "{picked}");
    assert!(!picked.contains("question"), "{picked}");
    assert_eq!(app.selected, Some(session));

    // Choosing the selected session again ends the draft and shows it.
    app.set_selected_session(session);
    let back = rendered_frame(&mut app, 80, 24);
    assert!(back.contains("second question"), "{back}");
}

#[tokio::test]
async fn ctrl_z_asks_the_event_loop_to_suspend_and_types_nothing() {
    let mut app = test_app().await;
    app.selected = Some(SessionId::new_v7());
    type_input(&mut app, "draft").await;
    app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .await;
    assert_eq!(app.pending_suspend, cfg!(unix));
    assert_eq!(app.input.as_str(), "draft");
    // A plain `z` is text.
    app.pending_suspend = false;
    type_input(&mut app, "z").await;
    assert!(!app.pending_suspend);
    assert_eq!(app.input.as_str(), "draftz");
}

#[tokio::test]
async fn pastes_into_picker_searches_keep_a_space_between_lines() {
    let mut app = test_app().await;
    for modal in [Modal::Sessions, Modal::Models, Modal::Agents] {
        app.modal = modal;
        app.handle_paste(" foo\r\nbar\n");
        let query = match modal {
            Modal::Sessions => app.session_search.query(),
            Modal::Models => app.model_search.query(),
            _ => app.agent_search.query(),
        };
        assert_eq!(query, "foo bar", "{modal:?}");
    }
}

#[tokio::test]
async fn ctrl_p_then_enter_never_quits_and_chosen_commands_lead_next_time() {
    let mut app = test_app().await;
    app.handle_key(ctrl_p()).await;
    let labels = app.palette_labels_for_test();
    assert!(
        labels
            .last()
            .is_some_and(|label| label.starts_with("/quit")),
        "{labels:?}"
    );
    app.handle_key(key(KeyCode::Enter)).await;
    assert!(!app.should_quit);

    // The command just chosen leads the next empty search.
    app.modal = Modal::None;
    app.palette = None;
    app.handle_key(ctrl_p()).await;
    type_input(&mut app, "usage").await;
    app.handle_key(key(KeyCode::Enter)).await;
    app.modal = Modal::None;
    app.palette = None;
    app.handle_key(ctrl_p()).await;
    assert!(
        app.palette_labels_for_test()
            .first()
            .is_some_and(|label| label.starts_with("/usage")),
        "{:?}",
        app.palette_labels_for_test()
    );
}

#[tokio::test]
async fn question_mark_in_an_empty_composer_opens_the_keys_and_types_one_there() {
    let mut app = test_app().await;
    app.handle_key(key(KeyCode::Char('?'))).await;
    assert_eq!(app.modal, Modal::Keys);
    assert_eq!(app.input.as_str(), "");
    let rendered = rendered_frame(&mut app, 100, 30);
    for section in crate::ui::keymap::KeySection::ALL {
        assert!(rendered.contains(section.title()), "{rendered}");
    }
    // Typing filters; a filter that matches nothing leaves the sections out.
    type_input(&mut app, "zzzz").await;
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(!rendered.contains("Approvals"), "{rendered}");
    app.handle_key(key(KeyCode::Esc)).await;
    assert_eq!(app.modal, Modal::None);

    // `?` in the empty filter closes it and starts a message with `?`.
    app.handle_key(key(KeyCode::Char('?'))).await;
    app.handle_key(key(KeyCode::Char('?'))).await;
    assert_eq!(app.modal, Modal::None);
    assert_eq!(app.input.as_str(), "?");
    // Mid-draft it is just text.
    app.handle_key(key(KeyCode::Char('?'))).await;
    assert_eq!(app.input.as_str(), "??");
    assert_eq!(app.modal, Modal::None);
}

#[tokio::test]
async fn new_goes_straight_to_the_composer_and_esc_returns_with_the_draft_kept() {
    let (mut app, session, _) = app_with_user_messages().await;
    app.run_command(SlashCommand::New).await;
    assert!(app.new_session_draft.is_some());
    assert_eq!(app.modal, Modal::None);
    type_input(&mut app, "first words").await;
    assert_eq!(app.input.as_str(), "first words");

    app.handle_key(key(KeyCode::Esc)).await;
    assert!(app.new_session_draft.is_none());
    assert_eq!(app.selected, Some(session));
    assert_eq!(app.input.as_str(), "");
    // `/new` brings the draft back.
    app.run_command(SlashCommand::New).await;
    assert_eq!(app.input.as_str(), "first words");
}

#[tokio::test]
async fn a_prompt_typed_into_the_new_sessions_agent_filter_can_start_it() {
    let mut app = test_app().await;
    app.run_command(SlashCommand::New).await;
    app.open_selection_modal(Modal::Agents);
    type_input(&mut app, "Fix the greeting in greet.py").await;
    assert!(app.filtered_agent_choices().is_empty());
    assert!(app.agent_filter_is_a_prompt());
    let rendered = rendered_frame(&mut app, 100, 30);
    assert!(rendered.contains("Fix the greeting"), "{rendered}");
    // Outside a new session's picker it is just a filter.
    app.new_session_draft = None;
    assert!(!app.agent_filter_is_a_prompt());
}

#[tokio::test]
async fn the_start_screen_lists_who_waits_then_recent_and_opens_one() {
    let mut app = test_app().await;
    let (waiting, recent, older) = (
        SessionId::new_v7(),
        SessionId::new_v7(),
        SessionId::new_v7(),
    );
    let base = jiff::Timestamp::now();
    for (session_id, minutes_ago) in [(older, 30), (waiting, 20), (recent, 1)] {
        let mut meta = session_meta(session_id);
        meta.last_activity = base - jiff::SignedDuration::from_mins(minutes_ago);
        if session_id == waiting {
            meta.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
        }
        app.sessions.push(meta);
    }
    rendered_frame(&mut app, 120, 30);
    // Who waits for the user leads, then the rest, newest first.
    let rows = app
        .hit_map
        .ux
        .start_rows
        .iter()
        .map(|(_, session_id)| *session_id)
        .collect::<Vec<_>>();
    assert_eq!(rows, [waiting, recent, older]);
    // Down then Enter in the empty composer opens the second row.
    app.handle_key(key(KeyCode::Down)).await;
    app.handle_key(key(KeyCode::Enter)).await;
    assert_eq!(app.selected, Some(recent));
    assert!(app.input.as_str().is_empty());
}

#[tokio::test]
async fn the_bar_counts_other_sessions_that_wait_and_opens_the_latest() {
    let mut app = test_app().await;
    let (viewed, first, second) = (
        SessionId::new_v7(),
        SessionId::new_v7(),
        SessionId::new_v7(),
    );
    let base = jiff::Timestamp::now();
    for (session_id, minutes_ago) in [(viewed, 0), (first, 5), (second, 20)] {
        let mut meta = session_meta(session_id);
        meta.last_activity = base - jiff::SignedDuration::from_mins(minutes_ago);
        meta.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
        app.sessions.push(meta);
    }
    app.selected = Some(viewed);
    rendered_frame(&mut app, 120, 30);
    // The viewed session says it waits on its own; the other two count.
    assert_eq!(app.waiting_elsewhere(), [first, second]);
    let badge = app.hit_map.ux.waiting_badge.expect("badge");
    let bar = frame_rows(&mut app, 120, 30)[usize::from(badge.y)].clone();
    assert!(bar.contains('✋') && bar.contains('2'), "{bar}");
    app.handle_click(badge.x, badge.y).await;
    assert_eq!(app.selected, Some(first));

    // Nothing waits elsewhere: no badge.
    for session in &mut app.sessions {
        session.needs_you.clear();
    }
    rendered_frame(&mut app, 120, 30);
    assert!(app.hit_map.ux.waiting_badge.is_none());
}

#[tokio::test]
async fn a_wide_screen_lists_sessions_in_a_sidebar_that_switches_and_hides() {
    let mut app = test_app().await;
    let (pinned, waiting, recent) = (
        SessionId::new_v7(),
        SessionId::new_v7(),
        SessionId::new_v7(),
    );
    let base = jiff::Timestamp::now();
    for (session_id, minutes_ago) in [(pinned, 30), (waiting, 20), (recent, 1)] {
        let mut meta = session_meta(session_id);
        meta.last_activity = base - jiff::SignedDuration::from_mins(minutes_ago);
        meta.pinned = session_id == pinned;
        if session_id == waiting {
            meta.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
        }
        app.sessions.push(meta);
    }
    // Too narrow: no sidebar.
    rendered_frame(&mut app, 120, 30);
    assert!(app.hit_map.ux.sidebar_rows.is_empty());

    rendered_frame(&mut app, 160, 30);
    let rows = app
        .hit_map
        .ux
        .sidebar_rows
        .iter()
        .map(|(_, session_id)| *session_id)
        .collect::<Vec<_>>();
    // Pinned, then waiting for the user, then recent.
    assert_eq!(rows, [pinned, waiting, recent]);
    // The conversation lays out beside it.
    let sidebar = app.hit_map.ux.sidebar_rows[0].0;
    let conversation = app.hit_map.conversation.expect("conversation");
    assert!(conversation.x > sidebar.right());

    // A click opens a session; Alt+↓ opens the next.
    app.handle_click(sidebar.x + 2, sidebar.y).await;
    assert_eq!(app.selected, Some(pinned));
    rendered_frame(&mut app, 160, 30);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT))
        .await;
    assert_eq!(app.selected, Some(waiting));

    // Ctrl+B hides it, and shows it again.
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))
        .await;
    rendered_frame(&mut app, 160, 30);
    assert!(app.hit_map.ux.sidebar_rows.is_empty());
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))
        .await;
    rendered_frame(&mut app, 160, 30);
    assert_eq!(app.hit_map.ux.sidebar_rows.len(), 3);
}

#[tokio::test]
async fn find_and_copy_agree_on_the_line_of_a_notice_after_the_transcript() {
    let (mut app, _, _) = app_with_user_messages().await;
    app.transient_notices.push("Äpfel".into());
    rendered_frame(&mut app, 100, 30);
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
        .await;
    for character in "äpfel".chars() {
        app.handle_key(key(KeyCode::Char(character))).await;
    }
    let find = app.ux.find.as_ref().expect("find bar");
    assert_eq!(find.hits.len(), 1);
    let line = find.hits[0].line;
    assert_eq!(line, app.layout_cache.layout.lines.len() + 1);
    app.selection = Some(TextSelection::Conversation {
        anchor: (line, 0),
        head: (line, u16::MAX),
    });
    assert!(app.selected_text().unwrap().contains("Äpfel"));
}

#[tokio::test]
async fn ctrl_f_finds_text_in_the_conversation_and_steps_through_it() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    assert!(app.store.apply_event(session_created(session, 1)));
    app.selected = Some(session);
    app.store
        .sessions
        .get_mut(&session)
        .expect("session")
        .transcript = (0..40)
        .map(|index| {
            TranscriptItem::user(if index % 10 == 3 {
                format!("message {index} mentions the Needle")
            } else {
                format!("message {index}")
            })
        })
        .collect();
    rendered_frame(&mut app, 100, 30);
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
        .await;
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character))).await;
    }
    // Typing went to the find bar, not the composer.
    assert!(app.input.as_str().is_empty());
    rendered_frame(&mut app, 100, 30);
    let find = app.ux.find.as_ref().expect("find bar");
    assert_eq!(find.hits.len(), 4);
    let first = find.hits[find.current];
    // The current hit is in view.
    let viewport = app.hit_map.conversation.expect("conversation");
    assert!(
        (app.conversation_scroll.offset
            ..app.conversation_scroll.offset + usize::from(viewport.height))
            .contains(&first.line)
    );

    // Enter moves to the next hit, Shift+Enter back.
    app.handle_key(key(KeyCode::Enter)).await;
    let find = app.ux.find.as_ref().expect("find bar");
    let second = find.hits[find.current];
    assert_ne!(second, first);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))
        .await;
    let find = app.ux.find.as_ref().expect("find bar");
    assert_eq!(find.hits[find.current], first);

    // Esc closes it; keys reach the composer again.
    app.handle_key(key(KeyCode::Esc)).await;
    assert!(app.ux.find.is_none());
    app.handle_key(key(KeyCode::Char('x'))).await;
    assert_eq!(app.input.as_str(), "x");
}
