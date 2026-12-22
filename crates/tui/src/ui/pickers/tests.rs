use std::collections::HashSet;

use cookie_agent_client_state::rows::SessionSortGroup;
use cookie_agent_protocol::{
    AgentId, ModelSelection, ProviderDescriptor, RunSelection, SessionId, SessionMeta,
    SessionOrigin, SessionStatus,
};

use ratatui::widgets::ListState;

use super::{
    SessionSearchDay, SessionSearchRow, clamp_tree_view, cycle_selection, flatten_tree,
    move_selection, provider_matches, session_matches, session_search_rows, short_id,
};

fn provider() -> ProviderDescriptor {
    serde_json::from_value(serde_json::json!({
            "id": "acme-ai",
            "display_name": "Acme AI",
            "presence": "current",
            "support": {"state": "supported", "reason": null},
            "setup_fields": [{
                "id": "region",
                "display_name": "Region",
                "help": "API region endpoint",
                "required": true,
                "default": "us-east-1",
                "validation": {"value_type": "string", "min_length": 1, "max_length": 32, "minimum": null, "maximum": null}
            }],
            "auth_methods": [{
                "id": "api-key",
                "display_name": "API key",
                "credentials": [{
                    "id": "api_key",
                    "display_name": "Acme API Key",
                    "help": "ACME_API_KEY credential",
                    "required": true,
                    "credential_type": "api_key"
                }]
            }],
            "configuration": "unconfigured",
            "effective_auth_state": "unavailable",
            "durable_connection": null,
            "quarantine": null,
            "documentation_url": null,
            "environment": [],
            "model_counts": {"available": 0, "quarantined": 0, "unsupported": 0, "needs_setup": 0, "needs_credentials": 0},
            "unavailable_models": []
        }))
        .expect("provider descriptor")
}

fn revision<T>(value: &str) -> T
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(serde_json::json!(format!("sha256:{}", value.repeat(64))))
        .expect("revision")
}

fn session_meta(session_id: SessionId) -> SessionMeta {
    SessionMeta {
        settings: Default::default(),
        cache_compaction: None,
        archived_at: None,
        needs_you: Vec::new(),
        subagents: 0,
        running_subagents: 0,
        queue: Vec::new(),
        cron: None,
        webhook: None,
        held: None,
        unread: false,
        pinned: false,
        project: None,
        session_id,
        origin: SessionOrigin::Root,
        short_id: None,
        cwd_identity: cookie_agent_protocol::CwdIdentity::new("/workspace").expect("cwd identity"),
        creation_selection: RunSelection {
            agent: AgentId::new("primary").expect("agent id"),
            model: ModelSelection {
                model: "provider/model".parse().expect("model key"),
                variant: None,
            },
            preset: None,
            acp_runtime: None,
        },
        runtime_revision: revision("1"),
        catalog_revision: revision("2"),
        provider_state_revision: revision("3"),
        model_revision: revision("4"),
        agent_revision: revision("5"),
        recipe_registry_revision: revision("6"),
        manifest_revision: revision("7"),
        title: None,
        title_updated_seq: 0,
        last_event_seq: 1,
        last_activity: "2026-08-06T12:00:00Z".parse().expect("timestamp"),
        last_agent_activity: None,
        last_incoming_message: None,
        status: SessionStatus::Idle,
        skipped_events: Vec::new(),
        attachments: Vec::new(),
        waiting_on: Vec::new(),
        delegated_attachments: Vec::new(),
    }
}

/// A session ID created at `at`.
fn session_id_at(at: &str) -> SessionId {
    let at = at.parse::<jiff::Timestamp>().expect("timestamp");
    let seconds = u64::try_from(at.as_second()).expect("after 1970");
    let nanos = u32::try_from(at.subsec_nanosecond()).expect("nanoseconds");
    SessionId(uuid::Uuid::new_v7(uuid::Timestamp::from_unix(
        uuid::NoContext,
        seconds,
        nanos,
    )))
}

fn tree(
    session_id: SessionId,
    children: Vec<cookie_agent_protocol::SessionTree>,
) -> cookie_agent_protocol::SessionTree {
    cookie_agent_protocol::SessionTree {
        session: session_meta(session_id),
        children,
    }
}

fn flattened(tree: &cookie_agent_protocol::SessionTree) -> Vec<(SessionId, usize)> {
    let mut entries = Vec::new();
    // Every parent's idle subagents open, so every session lists.
    fn ids(tree: &cookie_agent_protocol::SessionTree, out: &mut HashSet<SessionId>) {
        out.insert(tree.session.session_id);
        tree.children.iter().for_each(|child| ids(child, out));
    }
    let mut open = HashSet::new();
    ids(tree, &mut open);
    let folds = super::TreeFolds {
        open: &open,
        reveal: None,
    };
    flatten_tree(tree, 0, &HashSet::new(), &folds, &|_| true, &mut entries);
    entries
        .into_iter()
        .filter(|entry| entry.fold.is_none())
        .map(|entry| (entry.session_id, entry.depth))
        .collect()
}

#[test]
fn provider_filter_matches_id_and_display_name_case_insensitively() {
    let provider = provider();
    for query in ["acme", "ACME-AI", "me aI"] {
        assert!(provider_matches(&provider, query), "query {query}");
    }
    assert!(!provider_matches(&provider, "other-vendor"));
    assert!(!provider_matches(&provider, "region"));
    assert!(!provider_matches(&provider, "api_key"));
    assert!(provider_matches(&provider, ""));
}

#[test]
fn empty_picker_navigation_keeps_selection_absent() {
    let mut state = ListState::default().with_selected(Some(0));

    move_selection(&mut state, 0, false);
    assert_eq!(state.selected(), None);

    state.select(Some(0));
    cycle_selection(&mut state, 0, false);
    assert_eq!(state.selected(), None);
}

#[test]
fn session_filter_matches_title_and_untitled_placeholder_only() {
    let session_id = SessionId::new_v7();
    let mut session = SessionMeta {
        session_id,
        title: Some(
            cookie_agent_protocol::SessionTitle::new("Quarterly report cleanup").expect("title"),
        ),
        ..session_meta(session_id)
    };
    assert!(session_matches(&session, "quarterly"));
    assert!(session_matches(&session, "REPORT"));
    assert!(!session_matches(&session, "primary"));
    assert!(!session_matches(&session, &session_id.to_string()));
    assert!(!session_matches(&session, "unrelated words"));
    session.title = None;
    assert!(!session_matches(&session, "quarterly"));
    assert!(session_matches(&session, "UNTITLED"));
}

#[test]
fn session_search_groups_local_days_by_each_groups_sort_clock() {
    let now = "2026-08-06T12:00:00Z".parse().expect("timestamp");
    let mut pinned = session_meta(session_id_at("2026-08-02T09:00:00Z"));
    pinned.pinned = true;
    pinned.last_incoming_message = Some("2026-08-05T02:00:00Z".parse().expect("timestamp"));
    let mut pinned_legacy = session_meta(session_id_at("2026-08-04T11:00:00Z"));
    pinned_legacy.pinned = true;
    let mut unread = session_meta(session_id_at("2026-08-02T12:00:00Z"));
    unread.status = SessionStatus::Completed;
    unread.unread = true;
    unread.last_incoming_message = Some("2026-08-06T09:00:00Z".parse().expect("timestamp"));
    let mut active = session_meta(session_id_at("2026-08-05T12:00:00Z"));
    active.status = SessionStatus::Running;
    active.last_activity = "2026-08-06T11:00:00Z".parse().expect("timestamp");
    let mut read = session_meta(session_id_at("2026-08-01T12:00:00Z"));
    read.status = SessionStatus::Completed;
    read.last_incoming_message = Some("2026-08-03T12:00:00Z".parse().expect("timestamp"));
    let mut idle = session_meta(session_id_at("2026-08-04T12:00:00Z"));
    idle.last_activity = "2026-08-06T10:00:00Z".parse().expect("timestamp");
    let mut older = session_meta(session_id_at("2026-08-04T13:00:00Z"));
    older.last_activity = "2026-08-05T12:00:00Z".parse().expect("timestamp");

    let rows = session_search_rows(
        [
            &older,
            &active,
            &read,
            &idle,
            &pinned_legacy,
            &pinned,
            &unread,
        ],
        None,
        "",
        now,
        &jiff::tz::TimeZone::UTC,
        None,
        &[],
    );
    assert_eq!(
        rows.iter()
            .filter_map(SessionSearchRow::session_id)
            .collect::<Vec<_>>(),
        [
            &pinned,
            &pinned_legacy,
            &unread,
            &active,
            &read,
            &idle,
            &older
        ]
        .map(|meta| meta.session_id),
    );
    let headings = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| match row {
            SessionSearchRow::Header { group, day } => Some((index, *group, *day)),
            SessionSearchRow::Session { .. } => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        headings,
        [
            (0, SessionSortGroup::Pinned, SessionSearchDay::Yesterday),
            (
                2,
                SessionSortGroup::Pinned,
                SessionSearchDay::Date("2026-08-04".parse().expect("date"))
            ),
            (4, SessionSortGroup::Attention, SessionSearchDay::Today),
            (6, SessionSortGroup::Attention, SessionSearchDay::Yesterday),
            (8, SessionSortGroup::History, SessionSearchDay::Today),
            (11, SessionSortGroup::History, SessionSearchDay::Yesterday),
        ]
    );
}

/// A row marks a running session `⏳` and one a producer will wake `⏰`;
/// an idle, completed, or failed session carries no marker.
#[test]
fn session_rows_mark_running_and_waiting_sessions() {
    use cookie_agent_protocol::WaitingOn;
    let now = "2026-08-06T12:00:00Z".parse().expect("timestamp");
    let titled = |title: &str, status, waiting_on: &[WaitingOn]| {
        let mut meta = session_meta(SessionId::new_v7());
        meta.title = Some(cookie_agent_protocol::SessionTitle::new(title).expect("title"));
        meta.status = status;
        meta.waiting_on = waiting_on.to_vec();
        meta
    };
    let sessions = [
        titled("idle", SessionStatus::Idle, &[]),
        titled("failed", SessionStatus::Failed, &[]),
        titled("running", SessionStatus::Running, &[WaitingOn::Goal]),
        titled("goal", SessionStatus::Completed, &[WaitingOn::Goal]),
        titled("job", SessionStatus::Idle, &[WaitingOn::BackgroundCall]),
    ];
    let rows = session_search_rows(
        &sessions,
        None,
        "",
        now,
        &jiff::tz::TimeZone::UTC,
        None,
        &[],
    );
    let label = |title: &str| {
        rows.iter()
            .find_map(|row| match row {
                SessionSearchRow::Session { label, .. } if label.starts_with(title) => {
                    Some(label.clone())
                }
                _ => None,
            })
            .expect("row")
    };
    assert!(label("idle").starts_with("idle  ("), "{}", label("idle"));
    assert!(
        label("failed").starts_with("failed  ("),
        "{}",
        label("failed")
    );
    assert!(
        label("running").starts_with("running ⏳  ("),
        "{}",
        label("running")
    );
    assert!(label("goal").starts_with("goal ⏰  ("), "{}", label("goal"));
    assert!(label("job").starts_with("job ⏰  ("), "{}", label("job"));
}

#[test]
fn short_id_prefers_the_real_handle_and_falls_back_to_the_uuid_prefix() {
    let session_id = SessionId::new_v7();
    let mut meta = session_meta(session_id);
    meta.short_id = Some("explore_1a2b3c4d".into());
    assert_eq!(short_id(&meta), "explore_1a2b3c4d");
    meta.short_id = None;
    assert_eq!(short_id(&meta).len(), 8);
    assert!(session_id.to_string().starts_with(&short_id(&meta)));
}

#[test]
fn picker_rows_ellipsize_and_the_footer_explains_the_keys() {
    use ratatui::{Terminal, backend::TestBackend};

    let theme = crate::theme::Theme::default();
    let mut terminal = Terminal::new(TestBackend::new(30, 8)).expect("terminal");
    let mut state = ListState::default().with_selected(Some(0));
    terminal
        .draw(|frame| {
            super::render(
                frame,
                super::PickerChrome {
                    title: "Model",
                    empty_message: None,
                    hint: Some("↑↓ move · enter: select · esc: close"),
                },
                vec!["a/very/long/model-name[variant] — Display Name".to_owned()],
                frame.area(),
                &mut state,
                &theme,
            );
        })
        .expect("render picker");
    let buffer = terminal.backend().buffer();
    let text = (0..8)
        .flat_map(|y| (0..30).map(move |x| buffer[(x, y)].symbol().to_owned()))
        .collect::<String>();
    // The long row ellipsizes instead of clipping mid-word…
    assert!(text.contains('…'), "{text}");
    assert!(!text.contains("Display Name"), "{text}");
    // …and never spills over the right border.
    assert_eq!(buffer[(29, 1)].symbol(), "│");
    // The bottom border carries the key hints.
    assert!(text.contains("enter: select"), "{text}");
    assert!(text.contains("esc: close"), "{text}");
}

#[test]
fn flattening_retains_the_tree_order_and_depth() {
    let root = SessionId::new_v7();
    let first_parent = SessionId::new_v7();
    let second_parent = SessionId::new_v7();
    let first_child = SessionId::new_v7();
    let second_child = SessionId::new_v7();
    let tree = tree(
        root,
        vec![
            tree(first_parent, vec![tree(first_child, Vec::new())]),
            tree(second_parent, vec![tree(second_child, Vec::new())]),
        ],
    );
    assert_eq!(
        flattened(&tree),
        [
            (root, 0),
            (first_parent, 1),
            (first_child, 2),
            (second_parent, 1),
            (second_child, 2),
        ]
    );
}

#[test]
fn tree_view_keeps_selection_inside_the_visible_window() {
    let mut selection = 0;
    let mut offset = 0;
    clamp_tree_view(&mut selection, &mut offset, 20, 4);
    selection = 7;
    clamp_tree_view(&mut selection, &mut offset, 20, 4);
    assert_eq!(offset, 4);
    selection = 2;
    clamp_tree_view(&mut selection, &mut offset, 20, 4);
    assert_eq!(offset, 2);
    selection = 99;
    clamp_tree_view(&mut selection, &mut offset, 20, 4);
    assert_eq!((selection, offset), (19, 16));
}

#[test]
fn empty_or_zero_height_tree_view_resets_state() {
    let mut selection = 8;
    let mut offset = 5;
    clamp_tree_view(&mut selection, &mut offset, 0, 4);
    assert_eq!((selection, offset), (0, 0));
    selection = 8;
    offset = 5;
    clamp_tree_view(&mut selection, &mut offset, 20, 0);
    assert_eq!((selection, offset), (8, 0));
}
