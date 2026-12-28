//! Every clickable element hovers: the pointer resolver that clicks act on
//! is the one hover reads, and each hoverable target visibly restyles its
//! own cells.

use std::collections::BTreeSet;

use cookie_agent_protocol::{
    BackgroundActor, BackgroundCall, GoalRequirementStatus, GoalStatus, SessionId, SessionTree,
    ToolCallId,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect};

use crate::state::ToolStatus;
use crate::theme::{ColorLevel, Theme, ThemeKind};
use crate::ui::app::cron_panel::sample_crons;
use crate::ui::app::memory_panel::sample_memory;
use crate::ui::app::webhook_panel::sample_webhooks;
use crate::ui::app::*;
use crate::ui::management::{RuntimeView, sample_machines, sample_permissions};
use crate::ui::transcript::BlockId;

use super::support::*;

const WIDTH: u16 = 110;
const HEIGHT: u16 = 56;

thread_local! {
    /// The screen's width for [`draw`] and [`sweep`]: [`WIDTH`], or wider
    /// for what shows only on a wide screen.
    static SCREEN_WIDTH: std::cell::Cell<u16> = const { std::cell::Cell::new(WIDTH) };
}

fn draw(app: &mut App) -> Buffer {
    let width = SCREEN_WIDTH.with(std::cell::Cell::get);
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
    terminal
        .draw(|frame| app.draw_for_test(frame))
        .expect("render");
    terminal.backend().buffer().clone()
}

/// Every variant, so a new target cannot join the enum without this sweep
/// naming it.
fn kind(target: PointerTarget) -> &'static str {
    match target {
        PointerTarget::PaletteRow(_) => "palette row",
        PointerTarget::GoalClose => "goal close",
        PointerTarget::PermissionPanelMode => "permission panel mode",
        PointerTarget::PermissionEffect(_) => "permission effect",
        PointerTarget::PermissionRow(_) => "permission row",
        PointerTarget::BackgroundRow(_) => "background row",
        PointerTarget::BackgroundStop(_) => "background stop",
        PointerTarget::ForwardRow(_) => "forward row",
        PointerTarget::FilesRow(_) => "files row",
        PointerTarget::FilesPlace(_) => "files place",
        PointerTarget::RuntimeTab(_) => "runtime tab",
        PointerTarget::MachineRow(_) => "machine row",
        PointerTarget::MachineAction(_) => "machine action",
        PointerTarget::MemoryRow(_) => "memory row",
        PointerTarget::MemoryAction(_) => "memory action",
        PointerTarget::CronRow(_) => "cron row",
        PointerTarget::CronAction(_) => "cron action",
        PointerTarget::CronSession(_) => "cron session",
        PointerTarget::WebhookRow(_) => "webhook row",
        PointerTarget::WebhookAction(_) => "webhook action",
        PointerTarget::WebhookSession(_) => "webhook session",
        PointerTarget::WebhookEvent(_) => "webhook event",
        PointerTarget::OnboardingNotice(_) => "onboarding notice",
        PointerTarget::OnboardingTab(_) => "onboarding tab",
        PointerTarget::OnboardingAction(_) => "onboarding action",
        PointerTarget::ConfirmButton(_) => "confirm button",
        PointerTarget::RestartChoice(_) => "restart choice",
        PointerTarget::RestartBanner => "restart banner",
        PointerTarget::HeldResume => "held resume",
        PointerTarget::ConfigAction(_) => "config action",
        PointerTarget::PickerInput => "picker input",
        PointerTarget::PickerRow(_) => "picker row",
        PointerTarget::SessionPickerAction(_) => "session picker action",
        PointerTarget::SessionPickerEmptyScope => "session picker empty scope",
        PointerTarget::PermissionModeRow(_) => "permission mode row",
        PointerTarget::StartSession(_) => "start session",
        PointerTarget::ReconnectRetry => "reconnect retry",
        PointerTarget::ResumeRetry => "resume retry",
        PointerTarget::WaitingBadge => "waiting badge",
        PointerTarget::SidebarSession(_) => "sidebar session",
        PointerTarget::Unarchive => "unarchive",
        PointerTarget::SidebarChip(..) => "sidebar chip",
        PointerTarget::SidebarChevron(_) => "sidebar chevron",
        PointerTarget::SidebarSubagent(_) => "sidebar subagent",
        PointerTarget::ProviderSubmit => "provider submit",
        PointerTarget::ProviderCancel => "provider cancel",
        PointerTarget::ProviderField(_) => "provider field",
        PointerTarget::ApprovalAction(_) => "approval action",
        PointerTarget::ApprovalDetails => "approval details",
        PointerTarget::GoalAction(_) => "goal action",
        PointerTarget::GoalDetailsShortcut => "goal details shortcut",
        PointerTarget::BackgroundBar => "background bar",
        PointerTarget::PermissionMode => "permission mode",
        PointerTarget::SessionCost => "session cost",
        PointerTarget::SessionCache => "session cache",
        PointerTarget::ProjectLabel => "project label",
        PointerTarget::EventLevelFilter => "event level filter",
        PointerTarget::TitleSegment(_) => "title segment",
        PointerTarget::ComposerText => "composer text",
        PointerTarget::QueueEntry(_) => "queue entry",
        PointerTarget::QueueControl(_) => "queue dismiss",
        PointerTarget::QueueMore => "queue more",
        PointerTarget::NewOutput => "new output",
        PointerTarget::QueuePanelRow(_) => "queue panel row",
        PointerTarget::QueuePanelControl(_) => "queue panel dismiss",
        PointerTarget::Scrollbar(ScrollbarTarget::Conversation) => "conversation scrollbar",
        PointerTarget::Scrollbar(ScrollbarTarget::Input) => "composer scrollbar",
        PointerTarget::UserMessage(_) => "user message",
        PointerTarget::Outgoing(..) => "pending message action",
        PointerTarget::BackgroundButton(_) => "background button",
        PointerTarget::CompactionRevert(_) => "compaction revert",
        PointerTarget::CompactionCancel(_) => "compaction cancel",
        PointerTarget::CompactionRetry(_) => "compaction retry",
        PointerTarget::ToolLink(_) => "tool link",
        PointerTarget::DeferredPromptLink => "deferred prompt link",
        PointerTarget::FileOpen(_) => "file open",
        PointerTarget::SeenMedia(_) => "seen media",
        PointerTarget::TranscriptBlock(_) => "transcript block",
        PointerTarget::TranscriptLink(_) => "transcript link",
        PointerTarget::TreeExpand(_) => "tree expand",
        PointerTarget::TreeRow(_) => "tree row",
        PointerTarget::TreeFold(_) => "tree fold",
    }
}

/// Targets that live inside the conversation viewport.
fn is_transcript(target: PointerTarget) -> bool {
    matches!(
        target,
        PointerTarget::TranscriptBlock(_)
            | PointerTarget::BackgroundButton(_)
            | PointerTarget::CompactionRevert(_)
            | PointerTarget::CompactionCancel(_)
            | PointerTarget::CompactionRetry(_)
            | PointerTarget::ToolLink(_)
            | PointerTarget::DeferredPromptLink
            | PointerTarget::FileOpen(_)
            | PointerTarget::SeenMedia(_)
            | PointerTarget::UserMessage(_)
            | PointerTarget::Outgoing(..)
            | PointerTarget::TranscriptLink(_)
    )
}

/// Every theme kind at every colour level.
fn every_theme() -> impl Iterator<Item = Theme> {
    [ThemeKind::Default, ThemeKind::Dark]
        .into_iter()
        .flat_map(|kind| {
            [
                ColorLevel::None,
                ColorLevel::Ansi16,
                ColorLevel::Ansi256,
                ColorLevel::TrueColor,
            ]
            .into_iter()
            .map(move |level| Theme::new(kind, level))
        })
}

/// Sweep every cell of the frame. Wherever the pointer resolves a target,
/// hover resolves the same one unless it is a text field; and in every theme, hovering each hoverable target restyles at
/// least one of the cells that resolve to it, and a transcript target's
/// hover never leaves the conversation viewport. Returns the kinds of
/// target seen.
fn sweep(app: &mut App, surface: &str) -> BTreeSet<&'static str> {
    app.hover = None;
    draw(app);
    let mut targets: Vec<(PointerTarget, Vec<(u16, u16)>)> = Vec::new();
    let width = SCREEN_WIDTH.with(std::cell::Cell::get);
    for y in 0..HEIGHT {
        for x in 0..width {
            let Some(target) = app.pointer_target_at(x, y) else {
                assert_eq!(app.hover_target_at(x, y), None, "{surface} at {x},{y}");
                continue;
            };
            if target.is_hoverable() {
                assert_eq!(
                    app.hover_target_at(x, y),
                    Some(target),
                    "{surface} at {x},{y}"
                );
            } else {
                assert!(
                    matches!(
                        target,
                        PointerTarget::PickerInput | PointerTarget::ComposerText
                    ),
                    "{surface}: only text fields stay quiet, not {target:?}"
                );
                assert_eq!(app.hover_target_at(x, y), None, "{surface} at {x},{y}");
            }
            if is_transcript(target) {
                assert!(
                    app.hit_map
                        .conversation
                        .is_some_and(|viewport| viewport.contains((x, y).into())),
                    "{surface}: {target:?} resolves at {x},{y} outside the conversation"
                );
            }
            match targets.iter_mut().find(|(seen, _)| *seen == target) {
                Some((_, cells)) => cells.push((x, y)),
                None => targets.push((target, vec![(x, y)])),
            }
        }
    }
    let theme = app.theme.clone();
    for candidate in every_theme() {
        let key = candidate.key();
        app.theme = candidate;
        app.hover = None;
        let plain = draw(app);
        for (target, cells) in &targets {
            if !target.is_hoverable() {
                continue;
            }
            app.hover = Some(*target);
            let hovered = draw(app);
            let restyled = |x: u16, y: u16| hovered[(x, y)].style() != plain[(x, y)].style();
            assert!(
                cells.iter().any(|&(x, y)| restyled(x, y)),
                "{surface} in {key:?}: hovering {target:?} restyles none of its cells"
            );
            if is_transcript(*target) {
                let viewport = app.hit_map.conversation.expect("conversation");
                for position in hovered.area.positions() {
                    assert!(
                        !restyled(position.x, position.y) || viewport.contains(position),
                        "{surface} in {key:?}: hovering {target:?} restyles {position:?} outside the conversation"
                    );
                }
            }
        }
    }
    app.theme = theme;
    app.hover = None;
    targets.iter().map(|(target, _)| kind(*target)).collect()
}

/// A finished memory edit of `agent://builder`, and a finished memory
/// search that found `project://web/build`.
fn memory_calls() -> (crate::state::SessionState, crate::state::SessionState) {
    let edit = display_tool_state(
        hinted_presentation(
            "Edit memory agent://builder",
            cookie_agent_protocol::ToolHint::FILE_EDIT,
            Some("agent://builder"),
        ),
        ToolStatus::Completed,
        Vec::new(),
    );
    let search = display_tool_state(
        hinted_presentation(
            "Search memory",
            cookie_agent_protocol::ToolHint::SEARCH,
            Some("build"),
        ),
        ToolStatus::Completed,
        vec![cookie_agent_protocol::DisplayBlock::Link {
            url: "project://web/build".into(),
            label: Some("Build conventions".into()),
        }],
    );
    (edit, search)
}

fn background_call(job: &str) -> BackgroundCall {
    BackgroundCall {
        job: job.into(),
        tool: "bash".into(),
        tool_call_id: ToolCallId::new_v7(),
        display: Some("sleep 30".into()),
        started_at: jiff::Timestamp::now(),
        detached_at: jiff::Timestamp::now(),
        by: BackgroundActor::Model,
        agent_task: false,
    }
}

/// One session showing every content surface at once: an overflowing
/// conversation with user messages, a collapsed and a background-capable
/// running call, a tree whose child has its own child, background calls,
/// a goal, queued inputs (one from another client), and an overflowing
/// composer draft.
async fn content_app() -> (App, SessionId, ToolCallId) {
    let (mut app, session, run) = app_with_active_run().await;
    app.theme = Theme::new(ThemeKind::Default, ColorLevel::TrueColor);
    // The running call shows a picture, which its folded work row names.
    let running = display_tool_state(
        presentation("read", None),
        ToolStatus::Running,
        vec![cookie_agent_protocol::DisplayBlock::Media {
            artifact: cookie_agent_protocol::ArtifactRef {
                sha256: "c".repeat(64),
                byte_length: 3,
                media_type: "image/png".into(),
                filename: Some("plot.png".into()),
                folder: None,
            },
            alt: None,
        }],
    );
    let call_id = read_tool_id(&running);
    let done = read_tool_state("src/main.rs", ToolStatus::Completed, "output");
    {
        let state = app.store.sessions.get_mut(&session).expect("session");
        state
            .transcript
            .extend(tall_transcript_state(40).transcript);
        state.transcript.extend(done.transcript);
        state.tools.extend(done.tools);
        // An attached file, whose link opens it in the web page.
        let attached = super::figures::attachment_state(Some(super::figures::attached()));
        state.transcript.extend(attached.transcript);
        state.text_parts.extend(attached.text_parts);
        state.attachments.extend(attached.attachments);
        // A memory call, whose title row links to the memory, and an open
        // search whose results open theirs.
        let (memory, search) = memory_calls();
        state.transcript.extend(memory.transcript);
        state.tools.extend(memory.tools);
        let search_id = read_tool_id(&search);
        app.expanded_blocks
            .entry(session)
            .or_default()
            .insert(BlockId::Tool(search_id));
        state.transcript.extend(search.transcript);
        state.tools.extend(search.tools);
        // A result the display view cut, and history it has not loaded.
        state.tools.get_mut(&search_id).expect("search").cut =
            Some(cookie_agent_client_state::history::CutResult {
                seq: 8_000,
                bytes: 66_000,
                state: cookie_agent_client_state::history::CutState::Cut,
            });
        state
            .transcript
            .push(crate::state::TranscriptItem::History {
                id: 9_001,
                version: 0,
                before: 8_000,
                skipped: Some(3),
                older: None,
                loading: false,
                failed: None,
            });
        state.transcript.extend(running.transcript);
        state.tools.extend(running.tools);
        // A model's memory change, whose line opens the Memory panel.
        state
            .transcript
            .push(crate::state::TranscriptItem::MemoryChange {
                id: 9_000,
                seq: 9_000,
                change: cookie_agent_protocol::MemoryChangeKind::Saved,
                url: "project://web/build".into(),
            });
        state.tools.get_mut(&call_id).expect("call").backgroundable = true;
        state.background_calls = vec![background_call("job_1"), background_call("job_2")];
        state.estimated_cost_usd = Some(0.18);
        state.cache_clock = Some(cookie_agent_client_state::cache::CacheClock {
            sent_at: jiff::Timestamp::now(),
            stamp: cookie_agent_protocol::CacheTtlStamp {
                ttl_secs: 3_600,
                source: cookie_agent_protocol::CacheTtlSource::Set,
            },
        });
        let mut goal = test_goal(
            GoalStatus::Active,
            vec![goal_item(
                "Hover everything",
                GoalRequirementStatus::Pending,
            )],
        );
        // Only hover should differ between these frames. Keep elapsed time
        // clamped at zero so a clock tick cannot change the goal bar.
        goal.started_at = jiff::Timestamp::MAX;
        goal.updated_at = jiff::Timestamp::MAX;
        state.goal = Some(goal);
    }
    assert!(app.store.apply_event(user_input(
        session,
        1,
        run,
        "first question, see https://example.com/docs"
    )));
    assert!(app.store.apply_event(admitted(session, 2, run, "mine")));
    let mut theirs = admitted(session, 3, run, "theirs");
    theirs.origin = Some(
        cookie_agent_protocol::EventOrigin::new("client:tui-0192f3a45b6c7d8e9f00112233445566")
            .expect("origin"),
    );
    assert!(app.store.apply_event(theirs));
    // What waits: the restart notice (dismissable), this client's message
    // and another's, and a report, which fold into `+N more`.
    let mut theirs = queue_user(3, cookie_agent_protocol::InputDelivery::Steer, "theirs");
    theirs.origin = Some(
        cookie_agent_protocol::EventOrigin::new("client:tui-0192f3a45b6c7d8e9f00112233445566")
            .expect("origin"),
    );
    set_queue(
        &mut app,
        session,
        vec![
            queue_producer(
                cookie_agent_protocol::QueueItemKind::RestartNotice,
                "Daemon restarted",
            ),
            queue_user(2, cookie_agent_protocol::InputDelivery::Steer, "mine"),
            theirs,
            queue_producer(
                cookie_agent_protocol::QueueItemKind::SubagentReport,
                "a report",
            ),
        ],
    );
    let child = SessionId::new_v7();
    let grandchild = SessionId::new_v7();
    app.tree_root = Some(session);
    // The helper runs, so it and the worker above it show; the reviewer
    // is idle and folds behind its parent's fold line.
    app.tree = Some(SessionTree {
        session: titled_meta(session, "root", 1),
        children: vec![
            SessionTree {
                session: delegated_meta(child, session, "worker"),
                children: vec![SessionTree {
                    session: cookie_agent_protocol::SessionMeta {
                        status: cookie_agent_protocol::SessionStatus::Running,
                        ..delegated_meta(grandchild, session, "helper")
                    },
                    children: Vec::new(),
                }],
            },
            SessionTree {
                session: delegated_meta(SessionId::new_v7(), session, "reviewer"),
                children: Vec::new(),
            },
        ],
    });
    app.handle_paste("a\nb\nc\nd\ne\nf\ng\nh");
    (app, session, call_id)
}

#[tokio::test]
async fn every_clickable_element_hovers_visibly() {
    let mut seen = BTreeSet::new();

    let (mut app, session, _) = content_app().await;
    app.page_url = Some("http://127.0.0.1:7419/".into());
    // The events filter shows only once it is not the default.
    app.tui_config.minimum_event_level = crate::state::EventLevel::Debug;
    seen.extend(sweep(&mut app, "content"));
    // A message not sent offers retry and edit at the conversation's end.
    let unsent = cookie_agent_protocol::ClientRunId::new("unsent").expect("key");
    app.store
        .outbox
        .push(cookie_agent_client_state::outbox::Message {
            key: unsent.clone(),
            session: Some(session),
            content: "try again".into(),
            input: crate::state::ComposerInput::text("try again"),
            mode: cookie_agent_protocol::InputDelivery::Steer,
            selection: None,
            reset_fallback: false,
        });
    app.store.outbox.failed(&unsent, "the daemon refused it");
    app.conversation_scroll.bottom();
    seen.extend(sweep(&mut app, "pending message"));
    app.store.outbox.remove(&unsent);
    // The reduced transcript's work rows open and fold their blocks.
    app.tui_config.transcript = cookie_agent_client_state::transcript_mode::TranscriptMode::Reduced;
    let reduced = sweep(&mut app, "reduced transcript");
    assert!(
        app.hit_map
            .blocks
            .iter()
            .any(|hit| matches!(hit.id, BlockId::Work { .. })),
        "a work row on screen"
    );
    seen.extend(reduced);
    app.tui_config.transcript = cookie_agent_client_state::transcript_mode::TranscriptMode::Full;

    // Scrolled up while output arrived below: the `↓ new output` marker.
    app.conversation_scroll.scroll_to(0);
    draw(&mut app);
    app.conversation_scroll.new_below = true;
    seen.extend(sweep(&mut app, "scrolled up with new output"));
    app.conversation_scroll.bottom();
    draw(&mut app);

    // The strip's `+N more` opens the queue panel.
    let more = app.hit_map.queue_more.expect("queue fold");
    app.handle_click(more.x, more.y).await;
    assert_eq!(app.modal, Modal::Queue);
    seen.extend(sweep(&mut app, "queue panel"));
    app.modal = Modal::None;
    draw(&mut app);

    let bar = app.hit_map.background_bar.expect("background bar");
    app.handle_click(bar.x, bar.y).await;
    assert_eq!(app.modal, Modal::Background);
    seen.extend(sweep(&mut app, "background panel"));

    app.modal = Modal::None;
    draw(&mut app);
    let (details, _) = app
        .hit_map
        .goal_actions
        .iter()
        .copied()
        .find(|(_, action)| *action == GoalBarAction::Details)
        .expect("goal details");
    app.handle_click(details.x, details.y).await;
    assert_eq!(app.modal, Modal::GoalDetail);
    seen.extend(sweep(&mut app, "goal detail"));

    // An attachment's link to its file, and Allow and Deny of one that
    // waits for the user.
    for outcome in [
        super::figures::attached(),
        cookie_agent_protocol::AttachmentOutcome::PendingApproval,
    ] {
        let (mut shown, shown_session, _) = app_with_active_run().await;
        shown.theme = Theme::new(ThemeKind::Default, ColorLevel::TrueColor);
        shown.page_url = Some("http://127.0.0.1:7419/".into());
        {
            let attached = super::figures::attachment_state(Some(outcome));
            let state = shown
                .store
                .sessions
                .get_mut(&shown_session)
                .expect("session");
            state.transcript.extend(attached.transcript);
            state.text_parts.extend(attached.text_parts);
            state.attachments.extend(attached.attachments);
        }
        seen.extend(sweep(&mut shown, "attachment"));
        assert!(
            shown.hit_map.blocks.iter().any(|hit| matches!(
                hit.id,
                BlockId::AttachmentOpen(_) | BlockId::AttachmentAllow(_)
            )),
            "an attachment's target on screen"
        );
    }

    // The expanded tools row's link opens the deferred tools prompt.
    let (mut deferred, _) = deferred_tools_app().await;
    deferred.theme = Theme::new(ThemeKind::Default, ColorLevel::TrueColor);
    seen.extend(sweep(&mut deferred, "deferred tools"));
    deferred.open_deferred_prompt();
    assert_eq!(deferred.modal, Modal::GoalDetail);
    seen.extend(sweep(&mut deferred, "deferred tools prompt"));

    app.modal = Modal::None;
    app.open_command_palette();
    seen.extend(sweep(&mut app, "palette"));
    app.close_command_palette();

    app.open_selection_modal(Modal::Models);
    assert_eq!(app.modal, Modal::Models);
    seen.extend(sweep(&mut app, "model picker"));
    app.modal = Modal::None;

    let listed = app.sessions.clone();
    app.sessions = vec![titled_meta(session, "root", 1)];
    app.modal = Modal::Sessions;
    // With older sessions to show, so their button is swept too.
    app.session_window
        .read(Some("2026-09-01T00:00:00Z".parse().expect("cursor")));
    seen.extend(sweep(&mut app, "session picker"));
    app.session_window.reset();
    app.session_delete = Some(SessionDeletePrompt {
        session: titled_meta(session, "root", 1),
        subagents: Some(2),
    });
    seen.extend(sweep(&mut app, "session delete confirmation"));
    app.session_delete = None;
    // This directory has none: the empty state offers all directories.
    app.sessions = Vec::new();
    app.cwd = Some("/work/empty".into());
    seen.extend(sweep(&mut app, "empty session picker"));
    app.cwd = None;
    app.sessions = listed;
    app.modal = Modal::None;

    // Configuration waiting for a restart: the banner's button, then the
    // confirmation it opens.
    app.restart.config_status = Some(restart_waiting_status());
    seen.extend(sweep(&mut app, "restart banner"));
    let button = app.hit_map.restart_banner.expect("restart banner button");
    app.handle_click(button.x, button.y).await;
    assert_eq!(app.modal, Modal::RestartConfirm);
    seen.extend(sweep(&mut app, "restart confirmation"));
    app.modal = Modal::None;
    app.restart.config_status = None;

    // A held session: the banner's *resume* button.
    app.store.sessions.get_mut(&session).expect("session").held = Some(
        cookie_agent_protocol::Open::Known(cookie_agent_protocol::HeldReason::Stopped {}),
    );
    seen.extend(sweep(&mut app, "held banner"));
    app.store.sessions.get_mut(&session).expect("session").held = None;

    // The viewed session is archived: its page's *Unarchive*.
    app.archive.page = Some(crate::ui::app::archive::ArchivedPage {
        session_id: session,
        read: None,
        unarchiving: false,
        scroll: 0,
    });
    seen.extend(sweep(&mut app, "archived page"));
    app.archive.page = None;

    // The connection is down: the disconnect banner's *Retry now*.
    app.reconnecting = true;
    seen.extend(sweep(&mut app, "disconnect banner"));
    app.reconnecting = false;

    // Resuming the session failed: the composer's *Retry*, over its
    // placeholder, so with nothing typed.
    let typed = app.input.take();
    app.read_only_sessions.insert(
        session,
        crate::ui::app::ReadOnly::Failed("daemon unavailable".into()),
    );
    seen.extend(sweep(&mut app, "resume failed"));
    app.read_only_sessions.remove(&session);
    app.input.insert_text(&typed);

    // Another session waits for the user: the bar's badge.
    let waiting = cookie_agent_protocol::SessionId::new_v7();
    let mut meta = titled_meta(waiting, "waiting elsewhere", 1);
    meta.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
    app.sessions.push(meta);
    seen.extend(sweep(&mut app, "waiting badge"));

    // A wide screen: the session sidebar's rows, a root's chips line, and
    // expanded, its active subagents.
    SCREEN_WIDTH.with(|width| width.set(crate::ui::app::sidebar::SIDEBAR_MIN_WIDTH));
    seen.extend(sweep(&mut app, "session sidebar"));
    let busy = cookie_agent_protocol::SessionId::new_v7();
    let mut busy_meta = titled_meta(busy, "busy elsewhere", 1);
    busy_meta.subagents = 2;
    busy_meta.running_subagents = 1;
    busy_meta.waiting_on = vec![cookie_agent_protocol::WaitingOn::Subagent];
    let mut asking = delegated_meta(cookie_agent_protocol::SessionId::new_v7(), busy, "reviewer");
    asking.needs_you = vec![cookie_agent_protocol::NeedsYou::Approval];
    let mut working = delegated_meta(cookie_agent_protocol::SessionId::new_v7(), busy, "worker");
    working.status = cookie_agent_protocol::SessionStatus::Running;
    app.ux.sidebar_trees.install(
        &busy_meta,
        SessionTree {
            session: busy_meta.clone(),
            children: [asking, working]
                .into_iter()
                .map(|session| SessionTree {
                    session,
                    children: Vec::new(),
                })
                .collect(),
        },
    );
    app.sessions.push(busy_meta);
    seen.extend(sweep(&mut app, "sidebar chips"));
    app.ux.sidebar_trees.expanded.insert(busy);
    seen.extend(sweep(&mut app, "sidebar expanded root"));
    SCREEN_WIDTH.with(|width| width.set(WIDTH));
    app.sessions
        .retain(|session| session.session_id != waiting && session.session_id != busy);

    // The `/config` panel's action row: Reload from disk and Restart
    // daemon.
    app.modal = Modal::Config;
    app.config_panel.config = Some(crate::ui::transcript::tests::config_panel::sample_config());
    seen.extend(sweep(&mut app, "config panel"));
    app.config_panel = Default::default();
    app.modal = Modal::None;

    app.modal = Modal::Permissions;
    app.permission_panel.install(sample_permissions());
    app.permission_panel.selection.select(Some(7));
    seen.extend(sweep(&mut app, "permissions"));
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
        .await;
    assert!(app.permission_panel.form.is_some());
    seen.extend(sweep(&mut app, "permission form"));
    app.permission_panel.form = None;
    app.modal = Modal::None;

    app.modal = Modal::Runtimes;
    seen.extend(sweep(&mut app, "runtime panel"));
    app.runtime_panel.view = RuntimeView::Machines;
    app.runtime_panel.install_machines(Ok(sample_machines()));
    // A pinned runtime offers both of a runtime's actions.
    app.runtime_panel.machine_selection.select(Some(1));
    seen.extend(sweep(&mut app, "machines view"));
    app.runtime_panel.machine_selection.select(Some(0));
    seen.extend(sweep(&mut app, "machines view, a machine selected"));
    app.runtime_panel = Default::default();
    app.modal = Modal::None;

    app.open_memory_panel();
    app.memory_panel.listing = Some(Ok(sample_memory()));
    app.memory_panel.refresh = Default::default();
    // The second row is a memory, which offers every row action.
    app.memory_panel.selection.select(Some(1));
    seen.extend(sweep(&mut app, "memory panel"));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .await;
    assert!(app.memory_panel.confirm_delete.is_some());
    seen.extend(sweep(&mut app, "memory delete confirmation"));
    app.memory_panel = Default::default();
    app.modal = Modal::None;

    app.open_mode_picker();
    assert_eq!(app.modal, Modal::PermissionModes);
    seen.extend(sweep(&mut app, "permission mode picker"));
    app.modal = Modal::None;

    // With no session open, the start screen lists the sessions.
    let selected = app.selected.take();
    app.sessions.push(session_meta(SessionId::new_v7()));
    rendered_frame(&mut app, 120, 40);
    assert!(!app.hit_map.ux.start_rows.is_empty(), "start screen rows");
    seen.extend(sweep(&mut app, "start screen"));
    app.sessions.pop();
    app.selected = selected;

    // The panel opens on a daemon that keeps cron jobs; set it up as one.
    app.modal = Modal::Cron;
    app.cron_panel.listing = Some(Ok(sample_crons()));
    app.cron_panel.selection.select(Some(0));
    seen.extend(sweep(&mut app, "cron panel"));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .await;
    assert!(app.cron_panel.confirm_delete.is_some());
    seen.extend(sweep(&mut app, "cron delete confirmation"));
    app.cron_panel = Default::default();
    app.modal = Modal::None;

    // The webhooks panel, set up as on a daemon that keeps webhooks: the
    // first webhook delivers into a session and has an event.
    app.modal = Modal::Webhooks;
    app.webhook_panel.listing = Some(Ok(sample_webhooks()));
    app.webhook_panel.selection.select(Some(0));
    seen.extend(sweep(&mut app, "webhooks panel"));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .await;
    assert!(app.webhook_panel.confirm.is_some());
    seen.extend(sweep(&mut app, "webhook delete confirmation"));
    app.webhook_panel = Default::default();
    app.modal = Modal::None;

    // A daemon that is not set up: the notice, which takes the background
    // bar's row while no call runs in the background, then the panel's
    // steps.
    app.store
        .sessions
        .get_mut(&session)
        .expect("session")
        .background_calls
        .clear();
    app.onboarding.status = Some(crate::ui::app::onboarding::sample_status(&[
        cookie_agent_protocol::OnboardingRequirement::Provider,
        cookie_agent_protocol::OnboardingRequirement::DefaultModel,
    ]));
    seen.extend(sweep(&mut app, "onboarding notice"));
    app.activate_onboarding_action(crate::ui::app::onboarding::OnboardingAction::SetUp);
    assert_eq!(app.modal, Modal::Onboarding);
    seen.extend(sweep(&mut app, "onboarding panel"));
    app.onboarding.step = Some(cookie_agent_client_state::onboarding::OnboardingStep::UtilityModel);
    seen.extend(sweep(&mut app, "onboarding utility model step"));
    app.onboarding.step = Some(cookie_agent_client_state::onboarding::OnboardingStep::Address);
    app.activate_onboarding_action(crate::ui::app::onboarding::OnboardingAction::Answer(
        cookie_agent_client_state::address::AddressAnswer::OtherPeople,
    ));
    seen.extend(sweep(&mut app, "onboarding address step"));
    app.onboarding = Default::default();
    app.modal = Modal::None;

    app.begin_provider_form(multi_auth_provider());
    seen.extend(sweep(&mut app, "provider form"));
    app.provider_form = None;
    app.modal = Modal::None;

    app.store
        .sessions
        .get_mut(&session)
        .expect("session")
        .approvals
        .push(approval(session));
    seen.extend(sweep(&mut app, "approval"));

    // Boxed, as the next: with these apps too, the test's own future takes a
    // test thread's stack.
    seen.extend(Box::pin(idle_surfaces()).await);

    // A compaction in progress ends its divider in a cancel button, and a
    // failed one, the session idle, in a retry button.
    seen.extend(Box::pin(compaction_button_surfaces()).await);

    // The surfaces above reach every target there is.
    let missing = [
        "palette row",
        "goal close",
        "permission panel mode",
        "permission effect",
        "permission row",
        "background row",
        "background stop",
        "runtime tab",
        "machine row",
        "machine action",
        "memory row",
        "memory action",
        "cron row",
        "cron action",
        "cron session",
        "webhook row",
        "webhook action",
        "webhook session",
        "webhook event",
        "onboarding notice",
        "onboarding tab",
        "onboarding action",
        "confirm button",
        "restart choice",
        "restart banner",
        "held resume",
        "unarchive",
        "sidebar chip",
        "sidebar chevron",
        "sidebar subagent",
        "config action",
        "picker input",
        "picker row",
        "session picker action",
        "session picker empty scope",
        "permission mode row",
        "start session",
        "reconnect retry",
        "resume retry",
        "waiting badge",
        "sidebar session",
        "provider submit",
        "provider cancel",
        "provider field",
        "approval action",
        "approval details",
        "goal action",
        "goal details shortcut",
        "background bar",
        "permission mode",
        "session cost",
        "session cache",
        "project label",
        "event level filter",
        "title segment",
        "composer text",
        "queue entry",
        "queue dismiss",
        "queue more",
        "new output",
        "queue panel row",
        "queue panel dismiss",
        "conversation scrollbar",
        "composer scrollbar",
        "user message",
        "pending message action",
        "background button",
        "compaction revert",
        "compaction cancel",
        "compaction retry",
        "tool link",
        "deferred prompt link",
        "file open",
        "seen media",
        "transcript block",
        "transcript link",
        "tree expand",
        "tree row",
        "tree fold",
    ]
    .into_iter()
    .filter(|kind| !seen.contains(kind))
    .collect::<Vec<_>>();
    assert!(missing.is_empty(), "never swept: {missing:?}");
}

/// The sweep's surfaces of idle sessions: a project's, and the menus of
/// user messages and replies.
async fn idle_surfaces() -> BTreeSet<&'static str> {
    let mut seen = BTreeSet::new();
    // An idle session in a project: the bottom bar's project, and its
    // picker.
    let (mut app, _, _, _) = super::projects::project_app().await;
    seen.extend(sweep(&mut app, "project label"));
    app.open_project_picker();
    seen.extend(sweep(&mut app, "project picker"));

    let (mut app, _, _) = app_with_user_messages().await;
    rendered_frame(&mut app, WIDTH, HEIGHT);
    let hit = user_hit(&app, 2);
    app.handle_click(hit.rect.x + 2, hit.rect.y).await;
    assert_eq!(app.modal, Modal::UserMessage);
    seen.extend(sweep(&mut app, "user message menu"));
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::RevertConfirm);
    seen.extend(sweep(&mut app, "revert confirm"));

    // Finished replies end in their menu's footer, and a compaction's
    // header row in its revert button.
    let (mut replies, _) = app_with_finished_replies().await;
    seen.extend(sweep(&mut replies, "finished replies"));
    assert!(
        replies
            .hit_map
            .blocks
            .iter()
            .any(|hit| matches!(hit.id, BlockId::ReplyEnd(_))),
        "a reply's footer on screen"
    );
    let footer = reply_end_hit(&replies, 0);
    replies.handle_click(footer.rect.x + 4, footer.rect.y).await;
    assert_eq!(replies.modal, Modal::UserMessage);
    seen.extend(sweep(&mut replies, "reply menu"));
    seen
}

/// The sweep's surfaces of a compaction's divider buttons: one in
/// progress, then failed with the session idle.
async fn compaction_button_surfaces() -> BTreeSet<&'static str> {
    let (mut compacting, session) = app_with_finished_replies().await;
    let run = run_id();
    let invocation = cookie_agent_protocol::InternalAgentInvocationId::new_v7();
    let summary = |outcome: Option<cookie_agent_protocol::InternalAgentOutcome>| match outcome {
        None => cookie_agent_protocol::EventPayload::InternalAgentStarted {
            invocation_id: invocation,
            internal_run_id: cookie_agent_protocol::InternalAgentRunId::new_v7(),
            kind: cookie_agent_protocol::InternalAgentKind::ContextCompaction,
            backend: cookie_agent_protocol::InternalAgentBackend::Model {
                resolved_model: resolved_model(None),
            },
            call: cookie_agent_protocol::SafeInternalAgentCall {
                name: cookie_agent_protocol::SafeCode::new("context_compaction").unwrap(),
                input_summary: cookie_agent_protocol::SafeDisplayText::new("input").unwrap(),
                input_digest: cookie_agent_protocol::Sha256Digest::of_bytes(b"input"),
            },
        },
        Some(outcome) => cookie_agent_protocol::EventPayload::internal_agent_finished(
            invocation,
            cookie_agent_protocol::InternalAgentRunId::new_v7(),
            cookie_agent_protocol::InternalAgentKind::ContextCompaction,
            outcome,
        ),
    };
    assert!(
        compacting
            .store
            .apply_event(event(session, 12, run, summary(None)))
    );
    let mut seen = sweep(&mut compacting, "compacting");
    assert!(compacting.store.apply_event(event(
        session,
        13,
        run,
        summary(Some(cookie_agent_protocol::InternalAgentOutcome::Failed {
            failure: cookie_agent_protocol::InternalAgentFailure {
                code: cookie_agent_protocol::SafeCode::new("model_failure").unwrap(),
                message: cookie_agent_protocol::SafeErrorMessage::new("timed out").unwrap(),
                retryable: false,
                model_error: None,
            },
        })),
    )));
    seen.extend(sweep(&mut compacting, "failed compaction"));
    seen
}

/// A configuration status whose plugins and runtimes wait for a restart.
pub(super) fn restart_waiting_status() -> cookie_agent_protocol::ConfigStatus {
    cookie_agent_protocol::ConfigStatus {
        applied_revision: cookie_agent_protocol::ConfigRevision::new(format!(
            "sha256:{}",
            "2".repeat(64)
        ))
        .expect("revision"),
        restart_required: vec![
            cookie_agent_protocol::ConfigRestartPart::Plugins,
            cookie_agent_protocol::ConfigRestartPart::Runtimes,
        ],
        error: None,
        diagnostics: Vec::new(),
        native_compaction: Vec::new(),
        deferred_tools: Vec::new(),
    }
}

/// Cells of `rect` whose style differs between two frames.
fn restyled(before: &Buffer, after: &Buffer, rect: Rect) -> usize {
    rect.positions()
        .filter(|position| after[*position].style() != before[*position].style())
        .count()
}

#[tokio::test]
async fn a_tool_header_hover_stops_before_its_background_button() {
    let (mut app, session, call_id) = content_app().await;
    for expanded in [false, true] {
        if expanded {
            app.expanded_blocks
                .entry(session)
                .or_default()
                .insert(BlockId::Tool(call_id));
        }
        app.hover = None;
        let plain = draw(&mut app);
        let hit = *app
            .hit_map
            .blocks
            .iter()
            .find(|hit| hit.id == BlockId::Tool(call_id))
            .expect("call hit");
        let button = hit.action_rect.expect("background button");
        let header = hit.hover_rect.expect("header");
        // The button is its own target; the blank column before it and
        // the rest of the title row still toggle the call.
        for x in button.x..button.right() {
            assert_eq!(
                app.hover_target_at(x, button.y),
                Some(PointerTarget::BackgroundButton(call_id)),
                "expanded {expanded}"
            );
        }
        for x in [header.x, button.x - 1, button.right()] {
            assert_eq!(
                app.hover_target_at(x, button.y),
                Some(PointerTarget::TranscriptBlock(BlockId::Tool(call_id))),
                "expanded {expanded} at {x}"
            );
        }
        let gap = Rect::new(button.x - 1, button.y, header.right() - (button.x - 1), 1);
        let title = Rect::new(header.x, button.y, button.x - 1 - header.x, 1);

        // The header highlight covers the title and stops a column short
        // of the button, which stays exactly as drawn.
        app.hover = Some(PointerTarget::TranscriptBlock(BlockId::Tool(call_id)));
        let hovered = draw(&mut app);
        assert!(restyled(&plain, &hovered, title) > 0);
        assert_eq!(restyled(&plain, &hovered, gap), 0, "expanded {expanded}");
        let last = Rect::new(button.x - 2, button.y, 1, 1);
        assert_eq!(restyled(&plain, &hovered, last), 1, "expanded {expanded}");

        // The button fills alone; the title is untouched.
        app.hover = Some(PointerTarget::BackgroundButton(call_id));
        let hovered = draw(&mut app);
        assert_eq!(restyled(&plain, &hovered, title), 0);
        assert_eq!(
            restyled(&plain, &hovered, Rect::new(button.x - 1, button.y, 1, 1)),
            0
        );
        assert_eq!(
            restyled(&plain, &hovered, button),
            button.positions().count()
        );
    }

    // Clicks keep their meaning: the button backgrounds, the title toggles.
    app.hover = None;
    draw(&mut app);
    let hit = *app
        .hit_map
        .blocks
        .iter()
        .find(|hit| hit.id == BlockId::Tool(call_id))
        .expect("call hit");
    let button = hit.action_rect.expect("background button");
    app.status.clear();
    app.handle_click(button.x, button.y).await;
    assert!(app.status.is_empty(), "{}", app.status);
    app.handle_click(button.x - 1, button.y).await;
    assert!(!app.expanded_blocks[&session].contains(&BlockId::Tool(call_id)));

    // A row too narrow for the button keeps the whole header hover.
    let mut terminal = Terminal::new(TestBackend::new(44, HEIGHT)).expect("terminal");
    terminal
        .draw(|frame| app.draw_for_test(frame))
        .expect("render");
    let hit = *app
        .hit_map
        .blocks
        .iter()
        .find(|hit| hit.id == BlockId::Tool(call_id))
        .expect("call hit");
    assert_eq!(hit.action_rect, None);
    assert_eq!(
        hit.hover_cells(app.hit_map.conversation),
        vec![
            hit.hover_rect
                .expect("header")
                .intersection(app.hit_map.conversation.unwrap())
        ]
    );
}

/// A memory URL on a call's title row is a target of its own: it hovers
/// alone, the header around it hovers without it, and a click opens the
/// Memory panel at the memory while the rest of the row toggles the call.
/// A search result's row opens its memory too.
#[tokio::test]
async fn a_memory_url_on_a_title_row_opens_the_memory() {
    let (mut app, session, run) = app_with_active_run().await;
    app.theme = Theme::new(ThemeKind::Default, ColorLevel::TrueColor);
    let (memory, search) = memory_calls();
    let call_id = read_tool_id(&memory);
    let search_id = read_tool_id(&search);
    {
        let state = app.store.sessions.get_mut(&session).expect("session");
        state.transcript.extend(memory.transcript);
        state.tools.extend(memory.tools);
        state.transcript.extend(search.transcript);
        state.tools.extend(search.tools);
    }
    let _ = run;
    app.hover = None;
    let plain = draw(&mut app);
    let hit = *app
        .hit_map
        .blocks
        .iter()
        .find(|hit| hit.id == BlockId::Tool(call_id))
        .expect("call hit");
    let link = hit.link_rect.expect("memory link");
    let text = link
        .positions()
        .map(|position| plain[position].symbol().to_owned())
        .collect::<String>();
    assert_eq!(text, "agent://builder");
    for x in link.x..link.right() {
        assert_eq!(
            app.hover_target_at(x, link.y),
            Some(PointerTarget::ToolLink(call_id))
        );
    }
    let header = hit.hover_rect.expect("header");
    for x in [header.x, link.x - 1, link.right()] {
        assert_eq!(
            app.hover_target_at(x, link.y),
            Some(PointerTarget::TranscriptBlock(BlockId::Tool(call_id))),
            "at {x}"
        );
    }
    // The header highlight leaves the link and a column on each side.
    app.hover = Some(PointerTarget::TranscriptBlock(BlockId::Tool(call_id)));
    let hovered = draw(&mut app);
    assert!(
        restyled(
            &plain,
            &hovered,
            Rect::new(header.x, link.y, link.x - 1 - header.x, 1)
        ) > 0
    );
    assert_eq!(
        restyled(
            &plain,
            &hovered,
            Rect::new(link.x - 1, link.y, link.width + 2, 1)
        ),
        0
    );
    // The link hovers alone.
    app.hover = Some(PointerTarget::ToolLink(call_id));
    let hovered = draw(&mut app);
    assert!(restyled(&plain, &hovered, link) > 0);
    assert_eq!(
        restyled(
            &plain,
            &hovered,
            Rect::new(header.x, link.y, link.x - header.x, 1)
        ),
        0
    );

    app.hover = None;
    draw(&mut app);
    app.handle_click(link.x, link.y).await;
    assert_eq!(app.modal, Modal::Memory);
    assert_eq!(app.memory_panel.focus.as_deref(), Some("agent://builder"));
    assert!(
        !app.expanded_blocks
            .get(&session)
            .is_some_and(|blocks| blocks.contains(&BlockId::Tool(call_id))),
        "the link does not toggle the call"
    );

    // An open search: its result's row opens that memory.
    app.memory_panel = Default::default();
    app.modal = Modal::None;
    app.expanded_blocks
        .entry(session)
        .or_default()
        .insert(BlockId::Tool(search_id));
    draw(&mut app);
    let row = *app
        .hit_map
        .blocks
        .iter()
        .find(|hit| matches!(hit.id, BlockId::ToolMemory { call_id, block: 0 } if call_id == search_id))
        .expect("the result's row");
    let at = row.toggle_rect.expect("its click row");
    app.handle_click(at.x + 2, at.y).await;
    assert_eq!(app.modal, Modal::Memory);
    assert_eq!(
        app.memory_panel.focus.as_deref(),
        Some("project://web/build")
    );
}

#[tokio::test]
async fn a_tree_expand_marker_hovers_apart_from_its_row() {
    let (mut app, _, _) = content_app().await;
    let plain = draw(&mut app);
    let hit = *app
        .hit_map
        .tree_rows
        .iter()
        .find(|hit| hit.expand_rect.is_some())
        .expect("row with children");
    let marker = hit.expand_rect.expect("marker");
    let id = hit.session_id;
    assert_eq!(
        app.hover_target_at(marker.x, marker.y),
        Some(PointerTarget::TreeExpand(id))
    );
    assert_eq!(
        app.hover_target_at(marker.right(), marker.y),
        Some(PointerTarget::TreeRow(id))
    );
    let row = hit.hover_rect();
    assert!(row.x > marker.right(), "{row:?} {marker:?}");

    // The row glazes past the marker and its space; the marker stays put.
    app.hover = Some(PointerTarget::TreeRow(id));
    let hovered = draw(&mut app);
    assert_eq!(restyled(&plain, &hovered, marker), 0);
    assert_eq!(
        restyled(&plain, &hovered, Rect::new(marker.right(), marker.y, 1, 1)),
        0
    );
    assert!(restyled(&plain, &hovered, row) > 0);

    // The marker fills alone.
    app.hover = Some(PointerTarget::TreeExpand(id));
    let hovered = draw(&mut app);
    assert_eq!(restyled(&plain, &hovered, marker), 1);
    assert_eq!(restyled(&plain, &hovered, hit.rect), 1);

    // Clicking the marker collapses; clicking the row watches.
    app.hover = None;
    app.handle_click(marker.x, marker.y).await;
    assert!(app.collapsed_sessions.contains(&id));
    app.handle_click(row.x, row.y).await;
    assert_eq!(app.tree_cursor, Some(id));
}

#[tokio::test]
async fn background_bar_rows_and_stops_hover() {
    let (mut app, _, _) = content_app().await;
    let plain = draw(&mut app);
    let bar = app.hit_map.background_bar.expect("bar");
    assert_eq!(
        app.hover_target_at(bar.x, bar.y),
        Some(PointerTarget::BackgroundBar)
    );
    app.hover = Some(PointerTarget::BackgroundBar);
    let hovered = draw(&mut app);
    // Like the other bottom-bar segments: the text glaze over the bar.
    assert!(restyled(&plain, &hovered, bar) > 0);
    assert_eq!(
        restyled(&plain, &hovered, Rect::new(bar.right() - 1, bar.y, 1, 1)),
        1
    );
    app.hover = None;
    app.handle_click(bar.x, bar.y).await;
    assert_eq!(app.modal, Modal::Background);

    let plain = draw(&mut app);
    let (row, index) = app.hit_map.background_rows[1];
    let (stop, stop_index) = app.hit_map.background_stops[1];
    assert_eq!((index, stop_index), (1, 1));
    assert_eq!(
        app.hover_target_at(row.x, row.y),
        Some(PointerTarget::BackgroundRow(1))
    );
    assert_eq!(
        app.hover_target_at(stop.x, stop.y),
        Some(PointerTarget::BackgroundStop(1))
    );
    // Rows glaze like picker rows and leave their stop button alone.
    app.hover = Some(PointerTarget::BackgroundRow(1));
    let hovered = draw(&mut app);
    assert!(restyled(&plain, &hovered, row) > 0);
    assert_eq!(restyled(&plain, &hovered, stop), 0);
    // Stop buttons fill like approval buttons and leave their row alone.
    app.hover = Some(PointerTarget::BackgroundStop(1));
    let hovered = draw(&mut app);
    assert_eq!(restyled(&plain, &hovered, row), 0);
    assert!(restyled(&plain, &hovered, stop) > 0);

    // A row click selects; a click beside the rows still closes the panel.
    app.hover = None;
    app.handle_click(row.x, row.y).await;
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE))
        .await;
    app.handle_click(0, 0).await;
    assert_eq!(app.modal, Modal::None);
}

#[tokio::test]
async fn a_hidden_goal_bar_leaves_no_target_behind() {
    let (mut app, session, _) = content_app().await;
    draw(&mut app);
    let actions = app.hit_map.goal_actions.clone();
    assert!(!actions.is_empty());
    let shortcut = app.hit_map.goal_shortcut.expect("goal shortcut");
    // The goal goes away before the next frame: its stale bar geometry
    // neither hovers nor clicks.
    app.store.sessions.get_mut(&session).expect("session").goal = None;
    for (rect, _) in &actions {
        assert!(!matches!(
            app.hover_target_at(rect.x, rect.y),
            Some(PointerTarget::GoalAction(_))
        ));
    }
    assert_ne!(
        app.hover_target_at(shortcut.x, shortcut.y),
        Some(PointerTarget::GoalDetailsShortcut)
    );
    let (details, _) = actions[0];
    app.handle_click(details.x, details.y).await;
    assert_ne!(app.modal, Modal::GoalDetail);
    // The next frame drops the geometry altogether.
    draw(&mut app);
    assert!(app.hit_map.goal_actions.is_empty());
}

#[tokio::test]
async fn a_retired_goal_remains_clickable_from_the_footer() {
    let (mut app, session, _) = content_app().await;
    let goal = app
        .store
        .sessions
        .get_mut(&session)
        .unwrap()
        .goal
        .as_mut()
        .unwrap();
    goal.status = GoalStatus::Completed;
    let plain = draw(&mut app);
    assert!(app.hit_map.goal_actions.is_empty());
    let shortcut = app.hit_map.goal_shortcut.expect("goal shortcut");
    let target = app.hover_target_at(shortcut.x, shortcut.y);
    assert_eq!(target, Some(PointerTarget::GoalDetailsShortcut));
    app.hover = target;
    assert!(restyled(&plain, &draw(&mut app), shortcut) > 0);
    app.handle_click(shortcut.x, shortcut.y).await;
    assert_eq!(app.modal, Modal::GoalDetail);
}
