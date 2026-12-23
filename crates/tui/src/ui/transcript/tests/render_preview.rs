//! Visual preview for transcript design work: replays a real `events.jsonl`,
//! expands every tool and thinking block, renders the app, and dumps each
//! cell's symbol, colours and modifiers as one JSON array per row.
//! `scripts/tui_preview_png.py` turns the dump into a PNG.
//!
//! ```sh
//! PREVIEW_EVENTS=path/to/events.jsonl PREVIEW_OUT=/tmp/preview.jsonl \
//!     cargo test -p cookie_agent_tui render_preview -- --ignored
//! ```
//!
//! Optional: `PREVIEW_WIDTH` (110), `PREVIEW_HEIGHT` (120), `PREVIEW_OFFSET`
//! (scroll row; the tail is followed when unset), `PREVIEW_EVENT_LIMIT`
//! (replay only the first N events), `PREVIEW_DARK` (dark theme),
//! `PREVIEW_OPEN_WORK` (open the reduced mode's work rows too), and
//! `PREVIEW_TAIL_BYTES` (open the session newest first, as the display view
//! sends a window of that many bytes), `PREVIEW_PICKER` (`model` or `connect`),
//! and `PREVIEW_FILTER` (a search query in that picker). For a replay with a
//! goal, `PREVIEW_GOAL_DETAIL` opens details and `PREVIEW_GOAL_WAITING` supplies
//! the listing's background activity when previewing an idle session.
//! `PREVIEW_KEYS` presses keys first (see below), `PREVIEW_POINTER=x,y`
//! hovers a cell, and `PREVIEW_HELD` holds the session (see below).

use std::{collections::HashSet, path::Path};

use cookie_agent_protocol::StoredEvent;
use ratatui::{Terminal, backend::TestBackend};

use crate::theme::{ColorLevel, Theme, ThemeKind};
use crate::ui::transcript::BlockId;

use super::support::*;

#[tokio::test]
#[ignore = "manual visual preview"]
async fn render_preview() {
    let events_path = std::env::var("PREVIEW_EVENTS").expect("PREVIEW_EVENTS");
    let out = std::env::var("PREVIEW_OUT").expect("PREVIEW_OUT");
    let width: u16 = env_or("PREVIEW_WIDTH", 110);
    let height: u16 = env_or("PREVIEW_HEIGHT", 120);
    let offset: Option<usize> = std::env::var("PREVIEW_OFFSET")
        .ok()
        .map(|v| v.parse().unwrap());
    let dark = std::env::var("PREVIEW_DARK").is_ok();
    let limit: usize = env_or("PREVIEW_EVENT_LIMIT", usize::MAX);

    // Whole, as the daemon reads them: history format 2 keeps large values
    // in the tree's blobs.
    let events = cookie_agent_engine::events::load_whole_records(Path::new(&events_path))
        .unwrap()
        .into_iter()
        .take(limit)
        .collect::<Vec<StoredEvent>>();
    let session = events[0].session_id;
    let mut app = test_app().await;
    app.theme = Theme::new(
        if dark {
            ThemeKind::Dark
        } else {
            ThemeKind::Default
        },
        ColorLevel::TrueColor,
    );
    match std::env::var("PREVIEW_TAIL_BYTES") {
        Ok(budget) => open_newest_first(&mut app, events, budget.parse().unwrap()),
        Err(_) => assert!(app.store.rebuild_session(session, 1, events)),
    }
    app.selected = Some(session);
    app.tree_root = Some(session);
    // `PREVIEW_NOW` (RFC 3339) is the time live rows count to.
    if let Ok(now) = std::env::var("PREVIEW_NOW") {
        app.fixed_now = Some(now.parse().unwrap());
    }
    // `PREVIEW_PAGE_URL` gives the web page files' lines link into.
    app.page_url = std::env::var("PREVIEW_PAGE_URL").ok();
    let state = &app.store.sessions[&session];
    // Every call open, unless `PREVIEW_FOLDED` asks to see their headers.
    let mut expanded = state
        .tools
        .keys()
        .filter(|_| std::env::var("PREVIEW_FOLDED").is_err())
        .map(|id| BlockId::Tool(*id))
        .collect::<HashSet<_>>();
    let open_work = std::env::var("PREVIEW_OPEN_WORK").is_ok();
    for item in &state.transcript {
        if let crate::state::TranscriptItem::Assistant { id, children, .. } = item {
            for (index, child) in children.iter().enumerate() {
                if let crate::state::AssistantChild::Thinking { id, .. } = child {
                    expanded.insert(BlockId::Thinking(*id));
                }
                // Wherever a fold may start: only the real ones are read.
                if open_work {
                    expanded.insert(BlockId::Work {
                        item: *id,
                        child: u32::try_from(index).unwrap(),
                    });
                }
            }
        }
    }
    app.expanded_blocks.insert(session, expanded);
    if open_work {
        app.tui_config.transcript =
            cookie_agent_client_state::transcript_mode::TranscriptMode::Reduced;
    }

    // `PREVIEW_READ_ONLY=foreign`, or `failed:<error>`, shows the session as
    // another process's, or as one whose resume failed.
    if let Ok(read_only) = std::env::var("PREVIEW_READ_ONLY") {
        let reason = match read_only.split_once(':') {
            Some(("failed", error)) => crate::ui::app::ReadOnly::Failed(error.to_owned()),
            _ => crate::ui::app::ReadOnly::Foreign,
        };
        app.read_only_sessions.insert(session, reason);
    }

    // `PREVIEW_MACHINES=local=yunhao-labserver,unicorn=unicorn` labels calls as
    // that listing would.
    if let Ok(machines) = std::env::var("PREVIEW_MACHINES") {
        let listing = cookie_agent_protocol::RuntimesListResult {
            runtimes: machines
                .split(',')
                .map(|pair| {
                    let (runtime, machine) = pair.split_once('=').expect("runtime=machine");
                    cookie_agent_protocol::RuntimeListing {
                        runtime_id: cookie_agent_protocol::RuntimeId::new(runtime).unwrap(),
                        per_session: false,
                        connection_history: None,
                        lifetime: cookie_agent_protocol::RuntimeLifetime::Spawned,
                        connected: true,
                        capabilities: Vec::new(),
                        platform: None,
                        machine: Some(cookie_agent_protocol::MachineName::new(machine).unwrap()),
                        home: None,
                        message: None,
                        active_runs: 0,
                        background_calls: 0,
                    }
                })
                .collect(),
            instances: Vec::new(),
        };
        app.runtime_machines =
            Some(cookie_agent_client_state::call_machines::RuntimeMachines::from_listing(&listing));
    }

    if let Ok(picker) = std::env::var("PREVIEW_PICKER") {
        use crate::ui::slash::SlashCommand;
        let (client, _) = answering_client(|method, _| match method {
            "handshake" => Ok(serde_json::json!({
                "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
                "engine_version": "0.4.0",
                "origin": "client:tui-0192f3a45b6c7d8e9f00112233445566",
                "features": []
            })),
            _ => Err(serde_json::json!({"code": -32601, "message": "not scripted"})),
        });
        client.handshake().await.expect("preview handshake");
        app.client = client;
        app.providers = vec![catalog_provider()];
        let command = match picker.as_str() {
            "model" => SlashCommand::Model,
            "connect" => SlashCommand::Connect,
            _ => panic!("PREVIEW_PICKER must be model or connect"),
        };
        app.run_command(command).await;
        if let Ok(filter) = std::env::var("PREVIEW_FILTER") {
            type_input(&mut app, &filter).await;
        }
    }

    if std::env::var_os("PREVIEW_GOAL_WAITING").is_some() {
        let mut meta = session_meta(session);
        meta.waiting_on = vec![cookie_agent_protocol::WaitingOn::BackgroundCall];
        app.sessions.push(meta);
    }
    if std::env::var_os("PREVIEW_GOAL_DETAIL").is_some() {
        use crate::ui::app::Modal;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        app.handle_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE))
            .await;
        if app.modal != Modal::GoalDetail {
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                .await;
        }
        assert_eq!(app.modal, Modal::GoalDetail);
    }

    // `PREVIEW_ARCHIVE` shows archiving: `page` (the session's Archived
    // page), `picker` or `picker-archived` (`/sessions`, with the Archived
    // filter on for the latter), `agents` or `agents-open` (the Agents
    // panel's groups, folded or open), `chips` or `chips-open` (the
    // sidebar's chips under a root with active subagents, and expanded).
    if let Ok(scenario) = std::env::var("PREVIEW_ARCHIVE") {
        preview_archive(&mut app, session, &scenario).await;
    }

    // `PREVIEW_OUTBOX` shows a message on its way at the end, in one of
    // `sending`, `slow`, `preparing`, `offline`, `failed`, or `creating`.
    if let Ok(state) = std::env::var("PREVIEW_OUTBOX") {
        preview_outbox(&mut app, session, &state);
    }

    // `PREVIEW_HELD=agent_missing:<agent>` holds the session because its
    // agent is gone; `:subagent` after it shows it as a subagent.
    if let Ok(held) = std::env::var("PREVIEW_HELD") {
        let mut parts = held.split(':');
        assert_eq!(parts.next(), Some("agent_missing"), "{held}");
        let agent = cookie_agent_protocol::AgentId::new(parts.next().expect("an agent")).unwrap();
        app.store.sessions.get_mut(&session).unwrap().active_run = None;
        // The daemon derives it and logs nothing: the listing says it.
        let mut meta = session_meta(session);
        meta.held = Some(cookie_agent_protocol::Open::Known(
            cookie_agent_protocol::HeldReason::AgentMissing { agent },
        ));
        if parts.next() == Some("subagent") {
            meta.origin = cookie_agent_protocol::SessionOrigin::Delegated {
                root_session_id: cookie_agent_protocol::SessionId::new_v7(),
                parent_session_id: cookie_agent_protocol::SessionId::new_v7(),
                parent_run_id: cookie_agent_protocol::RunId::new_v7(),
                parent_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
                invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
                depth: 1,
            };
        }
        app.sessions.retain(|listed| listed.session_id != session);
        app.sessions.push(meta);
    }

    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw_for_test(frame)).unwrap();
    // `PREVIEW_KEYS` presses keys before the frame is dumped, `|`-separated:
    // `ctrl+p`, `esc`, `enter`, `up`, `down`, `tab`, `?`, a single
    // character, or `text:…` to type text.
    if let Ok(keys) = std::env::var("PREVIEW_KEYS") {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        for token in keys.split('|') {
            if let Some(text) = token.strip_prefix("text:") {
                type_input(&mut app, text).await;
                continue;
            }
            let key = match token {
                "esc" => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                "enter" => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                "up" => KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
                "down" => KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                "tab" => KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                ctrl if ctrl.starts_with("ctrl+") => KeyEvent::new(
                    KeyCode::Char(ctrl["ctrl+".len()..].chars().next().unwrap()),
                    KeyModifiers::CONTROL,
                ),
                other => KeyEvent::new(
                    KeyCode::Char(other.chars().next().unwrap()),
                    KeyModifiers::NONE,
                ),
            };
            app.handle_key(key).await;
            terminal.draw(|frame| app.draw_for_test(frame)).unwrap();
        }
    }
    // `PREVIEW_POINTER=x,y` hovers that cell.
    if let Ok(pointer) = std::env::var("PREVIEW_POINTER") {
        let (x, y) = pointer.split_once(',').expect("x,y");
        app.pointer = Some((x.parse().unwrap(), y.parse().unwrap()));
    }
    if let Some(offset) = offset {
        app.conversation_scroll.following = false;
        app.conversation_scroll.offset = offset;
    }
    terminal.draw(|frame| app.draw_for_test(frame)).unwrap();

    let buffer = terminal.backend().buffer();
    let mut dump = String::new();
    for y in 0..buffer.area.height {
        let row = (0..buffer.area.width)
            .map(|x| {
                let cell = &buffer[(x, y)];
                serde_json::json!([
                    cell.symbol(),
                    format!("{:?}", cell.fg),
                    format!("{:?}", cell.bg),
                    format!("{:?}", cell.modifier),
                ])
            })
            .collect::<Vec<_>>();
        dump.push_str(&serde_json::to_string(&row).unwrap());
        dump.push('\n');
    }
    std::fs::write(out, dump).unwrap();
}

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Opens `events`' session as a newest-first replay in the display view
/// delivers a window of `budget` bytes.
fn open_newest_first(app: &mut crate::ui::app::App, events: Vec<StoredEvent>, budget: usize) {
    use cookie_agent_protocol_transport::{ClientDelivery, ReplayHistory, ReplayWindow};
    let events = events
        .into_iter()
        .map(std::sync::Arc::new)
        .collect::<Vec<_>>();
    let session_id = events[0].session_id;
    let window = cookie_agent_protocol::display_view::tail_window(
        &events,
        cookie_agent_protocol::EventsView::Display,
        budget,
    );
    let final_seq = window.events.last().unwrap().seq;
    let mut deliveries = vec![ClientDelivery::ReplayStart {
        session_id,
        generation: 1,
        final_seq,
        rebuild: true,
        history: Some(Box::new(ReplayHistory {
            window: Some(ReplayWindow {
                header: window
                    .header
                    .iter()
                    .map(|event| (**event).clone())
                    .collect(),
                older_cursor: window.older_cursor,
                gap: window.gap,
            }),
            cut: window.cut.clone(),
        })),
    }];
    deliveries.extend(
        window
            .events
            .iter()
            .map(|event| ClientDelivery::ReplayEvent {
                session_id,
                generation: 1,
                final_seq,
                event: Box::new((**event).clone()),
            }),
    );
    deliveries.push(ClientDelivery::ReplayEnd {
        session_id,
        generation: 1,
        final_seq,
    });
    for delivery in deliveries {
        let _ = app.store.apply_delivery(delivery);
    }
}

/// Puts one message in the outbox, in `state`, for the preview.
fn preview_outbox(
    app: &mut crate::ui::app::App,
    session: cookie_agent_protocol::SessionId,
    state: &str,
) {
    use cookie_agent_client_state::outbox::Message;
    let key = cookie_agent_protocol::ClientRunId::new("preview").unwrap();
    let creating = state == "creating";
    if creating {
        app.new_session_draft = app.validated_draft_selection();
    }
    app.store.outbox.push(Message {
        key: key.clone(),
        session: (!creating).then_some(session),
        content: "Note: Second message.".into(),
        input: crate::state::ComposerInput::text("Note: Second message."),
        mode: cookie_agent_protocol::InputDelivery::Steer,
        selection: None,
        reset_fallback: false,
    });
    let ago = |seconds: i64| jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
    let mut entry = app.store.outbox.remove(&key).unwrap();
    match state {
        "sending" | "creating" => {
            entry.sent_at = ago(2);
            entry.heard_at = ago(2);
        }
        "slow" => {
            entry.sent_at = ago(14);
            entry.heard_at = ago(14);
        }
        "preparing" => entry.sent_at = ago(9),
        _ => {}
    }
    app.store.outbox.restore([entry]);
    match state {
        "preparing" => app.store.outbox.preparing(
            &key,
            cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::RunPreparingStage::StartingRuntime {
                    runtime: "box".into(),
                },
            ),
        ),
        "offline" => app.store.outbox.offline(&key),
        "failed" => app
            .store
            .outbox
            .failed(&key, "the daemon closed the connection"),
        _ => {}
    }
}

/// Sets up the archiving scenario `scenario` around `session`.
async fn preview_archive(
    app: &mut crate::ui::app::App,
    session: cookie_agent_protocol::SessionId,
    scenario: &str,
) {
    use cookie_agent_protocol::{NeedsYou, SessionId, SessionMeta, SessionStatus, SessionTree};
    let ago = |hours: i64| jiff::Timestamp::now() - jiff::SignedDuration::from_hours(hours);
    let root = |id: SessionId, title: &str, hours: i64| SessionMeta {
        last_activity: ago(hours),
        ..titled_meta(id, title, 1)
    };
    let archived = |meta: SessionMeta, hours: i64| SessionMeta {
        archived_at: Some(ago(hours)),
        ..meta
    };
    let mut running = root(SessionId::new_v7(), "Refactor the session store", 1);
    running.status = SessionStatus::Running;
    running.subagents = 4;
    running.running_subagents = 2;
    app.sessions = vec![
        root(session, "Fix the parser's error recovery", 2),
        running,
        root(SessionId::new_v7(), "Release notes for 0.5", 30),
        root(SessionId::new_v7(), "Bisect the flaky wake test", 50),
        archived(
            root(SessionId::new_v7(), "Migrate the history format", 200),
            30,
        ),
        archived(
            root(SessionId::new_v7(), "Benchmark sweep on unicorn", 300),
            120,
        ),
        archived(
            root(SessionId::new_v7(), "Draft the archiving spec", 400),
            220,
        ),
    ];
    let child = |agent: &str, title: &str, status: SessionStatus, hours: i64| SessionMeta {
        title: titled_meta(session, title, 1).title,
        status,
        last_activity: ago(hours),
        ..delegated_meta(SessionId::new_v7(), session, agent)
    };
    let leaf = |session| SessionTree {
        session,
        children: Vec::new(),
    };
    match scenario {
        "page" => {
            let meta = archived(root(session, "Fix the parser's error recovery", 200), 30);
            app.sessions[0] = meta.clone();
            app.archive.page = Some(crate::ui::app::archive::ArchivedPage {
                session_id: session,
                read: Some(Ok(crate::ui::app::archive::ArchivedRead {
                    session: meta,
                    archive: Some(cookie_agent_protocol::SessionArchive {
                        archived_with: session,
                        result: Some(
                            "Fixed the parser's error recovery.\n\n\
                             - **Unclosed strings** now end at the line break and report \
                             one error instead of swallowing the rest of the file.\n\
                             - Recovery resumes at the next statement, so later errors \
                             still show.\n\n\
                             Tests: `cargo nextest run -p parser` passes (212 tests); \
                             the fuzz corpus found no new crashes in 10 minutes."
                                .into(),
                        ),
                    }),
                })),
                unarchiving: false,
                scroll: 0,
            });
        }
        "picker" | "picker-archived" => {
            app.archive.listing = scenario == "picker-archived";
            app.modal = crate::ui::app::Modal::Sessions;
            app.note_sessions_changed();
            app.session_search.focus_list();
            app.picker_state.select(Some(0));
        }
        "agents" | "agents-open" => {
            let mut waiting = child("reviewer", "Review the diff", SessionStatus::Idle, 0);
            waiting.needs_you = vec![NeedsYou::Approval];
            app.tree = Some(SessionTree {
                session: app.sessions[0].clone(),
                children: vec![
                    leaf(child(
                        "worker",
                        "Port the lexer tests",
                        SessionStatus::Running,
                        0,
                    )),
                    leaf(waiting),
                    leaf(child(
                        "explore",
                        "Find the recovery points",
                        SessionStatus::Completed,
                        3,
                    )),
                    leaf(child(
                        "worker",
                        "Fix unclosed strings",
                        SessionStatus::Completed,
                        4,
                    )),
                    leaf(child(
                        "worker",
                        "Fix unclosed comments",
                        SessionStatus::Completed,
                        5,
                    )),
                    leaf(archived(
                        child(
                            "explore",
                            "Survey other parsers",
                            SessionStatus::Completed,
                            60,
                        ),
                        20,
                    )),
                    leaf(archived(
                        child("worker", "First attempt", SessionStatus::Completed, 70),
                        20,
                    )),
                ],
            });
            app.run_command(crate::ui::slash::SlashCommand::ShowAgentPanel)
                .await;
            if scenario == "agents-open" {
                app.archive.open_groups.insert(session);
            }
        }
        "chips" | "chips-open" => {
            // The second root: one subagent waits, four run, of 23.
            let busy = app.sessions[1].clone();
            let busy = SessionMeta {
                subagents: 23,
                running_subagents: 4,
                waiting_on: vec![cookie_agent_protocol::WaitingOn::Subagent],
                ..busy
            };
            app.sessions[1] = busy.clone();
            let sub = |agent: &str, title: &str, status: SessionStatus| SessionMeta {
                title: titled_meta(busy.session_id, title, 1).title,
                status,
                ..delegated_meta(SessionId::new_v7(), busy.session_id, agent)
            };
            let mut asking = sub("reviewer", "Review the store diff", SessionStatus::Idle);
            asking.needs_you = vec![NeedsYou::Approval];
            let porter = sub("worker", "Port the index", SessionStatus::Running);
            let mut callers = sub("explore", "Find the index callers", SessionStatus::Running);
            if let cookie_agent_protocol::SessionOrigin::Delegated {
                parent_session_id,
                depth,
                ..
            } = &mut callers.origin
            {
                *parent_session_id = porter.session_id;
                *depth = 2;
            }
            let mut children = vec![
                leaf(asking),
                SessionTree {
                    session: porter,
                    children: vec![leaf(callers)],
                },
                leaf(sub("worker", "Split the writer", SessionStatus::Running)),
                leaf(sub(
                    "worker",
                    "Benchmark compaction",
                    SessionStatus::Running,
                )),
            ];
            for index in 0..18 {
                children.push(leaf(sub(
                    "explore",
                    &format!("Survey {index}"),
                    SessionStatus::Completed,
                )));
            }
            app.ux.sidebar_trees.install(
                &busy,
                SessionTree {
                    session: busy.clone(),
                    children,
                },
            );
            if scenario == "chips-open" {
                app.ux.sidebar_trees.expanded.insert(busy.session_id);
            }
        }
        other => panic!("PREVIEW_ARCHIVE {other} is not a scenario"),
    }
}
