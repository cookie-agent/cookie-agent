//! A session's `settings.json` (`docs/site/specs/session-setup.md` section 4).

use std::path::PathBuf;

use cookie_agent_protocol::{
    PermissionAction, PermissionEffect, PermissionMode, PermissionRule, SessionModelSettings,
    SessionSettings, SkillPattern, SkillRule, SkillState, ToolExposure, TreeApprovalGrant,
    TreeApprovalGrantId, WildcardPattern,
};

use super::super::{LAYOUT_MARKER_FILE, SETTINGS_FILE, SessionLocation, settings_file};
use super::*;

fn store_in(temporary: &tempfile::TempDir) -> Arc<SessionStore> {
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    SessionStore::open(&temporary.path().join("data"), &cwd).expect("store")
}

fn folder(store: &SessionStore, id: SessionId) -> PathBuf {
    store.resolve_dir(id).expect("a session's folder")
}

fn log_bytes(store: &SessionStore, id: SessionId) -> Vec<u8> {
    fs::read(folder(store, id).join(EVENTS_FILE)).expect("the log")
}

fn file(store: &SessionStore, id: SessionId) -> Option<SessionSettings> {
    settings_file::read(&folder(store, id)).expect("a readable settings file")
}

/// A grant as the golden coding tree recorded it, under a new ID for `root`.
fn grant(root: SessionId) -> TreeApprovalGrant {
    let mut grant: TreeApprovalGrant = serde_json::from_value(serde_json::json!({
        "approval_id": "01a276c0-d962-71c0-9f8b-b3275bb61c30",
        "capabilities": [{"action": "web_fetch", "operation": "web_fetch:call"}],
        "created_at": "2026-12-14T22:51:19.848039895Z",
        "grant_id": "01a276c0-d9a8-7351-a499-252195f71e90",
        "operation_fingerprint": {
            "digest": "fe3d08cef79214f8deb1014c0bc102e062cdf6d50608bd5b9f6e3961284175dc"
        },
        "resources": [{
            "binding_digest": {
                "digest": "05d5450980fdba6511da35e63a791c897f2bcc8ad8577fca453690cfe2a85523"
            },
            "binding_lifetime": "restart_stable",
            "boundary": {"type": "exact"},
            "canonical": "web_fetch:238313a2809a464b573d85e834f977c583f8e3e4edea92a3ca18ab337404cccd",
            "capability": "web_fetch",
            "source": "primary_operation"
        }],
        "root_session_id": root,
        "runtime_id": "local"
    }))
    .expect("a grant");
    grant.grant_id = TreeApprovalGrantId::new_v7();
    grant
}

fn exposure() -> ToolExposure {
    ToolExposure {
        skills: vec![SkillRule {
            skill: SkillPattern::new("release-notes").unwrap(),
            state: SkillState::On,
            from_project: false,
        }],
        ..ToolExposure::default()
    }
}

fn rule() -> PermissionRule {
    PermissionRule::new(
        PermissionAction::BASH,
        WildcardPattern::new("git *").unwrap(),
        PermissionEffect::Allow,
    )
}

fn picked() -> SessionModelSettings {
    SessionModelSettings {
        selection: crate::test_support::run_selection("other"),
        choice: None,
        settled_fallback: false,
    }
}

/// Every kind of setting the store keeps, changed on `id` one at a time.
fn change_everything(store: &SessionStore, id: SessionId) {
    store
        .update_settings(id, |settings| settings.model = Some(picked()))
        .expect("a model pick");
    store
        .update_settings(id, |settings| {
            settings.permission_overlay.rules = vec![rule()];
        })
        .expect("a rule");
    store
        .update_settings(id, |settings| {
            settings.permission_mode = Some(PermissionMode::Ask);
        })
        .expect("a mode");
    store
        .update_settings(id, |settings| settings.tool_exposure = exposure())
        .expect("an exposure");
    store.commit_tree_grant(grant(id)).expect("a tree approval");
}

#[test]
fn each_change_writes_the_file_once_and_appends_nothing() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let session = persist_test_session(&store);
    let log = log_bytes(&store, session);
    let mut revision = file(&store, session).map_or(0, |settings| settings.revision);
    let changes: [&dyn Fn(); 5] = [
        &|| {
            store
                .update_settings(session, |s| s.model = Some(picked()))
                .unwrap();
        },
        &|| {
            store
                .update_settings(session, |s| {
                    s.permission_mode = Some(PermissionMode::Ask);
                })
                .unwrap();
        },
        &|| {
            store
                .update_settings(session, |s| s.tool_exposure = exposure())
                .unwrap();
        },
        &|| {
            store
                .update_settings(session, |s| {
                    s.permission_overlay.rules = vec![rule()];
                })
                .unwrap();
        },
        &|| store.commit_tree_grant(grant(session)).unwrap(),
    ];
    for change in changes {
        change();
        let written = file(&store, session).expect("a settings file");
        assert_eq!(written.revision, revision + 1, "one write per change");
        revision = written.revision;
        assert_eq!(&written, store.get(session).unwrap().settings());
    }
    assert_eq!(log_bytes(&store, session), log, "no record for a setting");
    let written = file(&store, session).unwrap();
    let meta = store.get(session).unwrap().meta.clone();
    drop(store);

    let store = store_in(&temporary);
    let reopened = store.get(session).expect("a reopen");
    assert_eq!(reopened.settings(), &written);
    assert_eq!(reopened.meta.settings, meta.settings);
    assert_eq!(reopened.permission_overlay, written.permission_overlay);
    assert_eq!(
        meta.settings.model.as_ref().map(|model| &model.selection),
        Some(&picked().selection)
    );
}

#[test]
fn a_revert_keeps_the_settings_and_takes_the_model_of_the_last_kept_run() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let session = persist_test_session(&store);
    let run_started = store
        .get(session)
        .unwrap()
        .log
        .state()
        .latest_run_started()
        .expect("a run")
        .seq;
    change_everything(&store, session);
    let before = file(&store, session).unwrap();

    store.truncate(session, run_started).expect("a revert");
    let after = file(&store, session).unwrap();
    assert_eq!(after.permission_overlay, before.permission_overlay);
    assert_eq!(after.permission_mode, before.permission_mode);
    assert_eq!(after.tool_exposure, before.tool_exposure);
    assert_eq!(after.tree_grants, before.tree_grants);
    assert_eq!(
        after.model,
        Some(SessionModelSettings {
            selection: crate::test_support::run_selection("test"),
            choice: None,
            settled_fallback: false,
        }),
        "the kept run's model, not the pick after it"
    );
    assert_eq!(store.get(session).unwrap().settings(), &after);

    store.truncate(session, 1).expect("a revert past every run");
    let after = file(&store, session).unwrap();
    assert_eq!(after.model, None, "no run is kept");
    assert_eq!(after.permission_mode, before.permission_mode);
}

#[test]
fn a_fork_copies_the_settings_with_its_grants_on_the_new_root() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let source = persist_test_session(&store);
    change_everything(&store, source);
    let copied = file(&store, source).unwrap();
    let tip = store.get(source).unwrap().log.physical_tip_seq();

    let fork = store
        .fork(
            source,
            tip,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        )
        .expect("a fork");
    let forked = file(&store, fork).expect("the fork's settings file");
    assert_eq!(forked.model, copied.model);
    assert_eq!(forked.permission_overlay, copied.permission_overlay);
    assert_eq!(forked.permission_mode, copied.permission_mode);
    assert_eq!(forked.tool_exposure, copied.tool_exposure);
    assert_eq!(forked.tree_grants.len(), copied.tree_grants.len());
    for (forked, copied) in forked.tree_grants.iter().zip(&copied.tree_grants) {
        assert_eq!(forked.root_session_id, fork);
        assert_ne!(forked.grant_id, copied.grant_id);
        assert_eq!(forked.operation_fingerprint, copied.operation_fingerprint);
    }
    assert_eq!(store.get(fork).unwrap().settings(), &forked);
}

/// The golden coding tree of format 8, which recorded a tree approval, in a
/// store; returns its root.
fn golden_coding_tree(temporary: &tempfile::TempDir) -> SessionId {
    let store = store_in(temporary);
    let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures/history")
        .join(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT.to_string())
        .join("coding/01a276c0-6d2a-7303-93a7-7994c35c96c6");
    let root = "01a276c0-6d2a-7303-93a7-7994c35c96c6".parse().unwrap();
    super::state_file::copy_directory(&golden, &store.path_for(SessionLocation::Root, root));
    root
}

#[test]
fn a_format_eight_log_reads_its_settings_from_its_folds_and_writes_them_when_taken() {
    let temporary = private_tempdir();
    let root = golden_coding_tree(&temporary);
    let store = store_in(&temporary);
    let log = log_bytes(&store, root);

    // A read derives them in memory and writes nothing.
    let derived = store.get(root).expect("a read").settings().clone();
    assert!(derived.model.is_some());
    assert!(file(&store, root).is_none());
    assert_eq!(log_bytes(&store, root), log);
    drop(store);

    // A crash between the file and the marker left a file the log does not
    // vouch for: it is derived again.
    let store = store_in(&temporary);
    settings_file::write(
        &folder(&store, root),
        &SessionSettings {
            revision: 7,
            permission_mode: Some(PermissionMode::Yolo),
            ..SessionSettings::default()
        },
    )
    .unwrap();
    store.open_for_write(root).expect("an adoption");
    let mut written = file(&store, root).expect("written as the tree is taken");
    // The overlay epoch stays the log's, which pending approvals recorded.
    assert_eq!(written.overlay_revision, derived.overlay_revision);
    assert_eq!(written.revision, derived.revision + 1);
    written.revision = derived.revision;
    // The tree's grants come from its tree load, whichever log recorded them.
    assert_eq!(written.tree_grants.len(), 1, "the recorded grant");
    written.tree_grants.clear();
    assert_eq!(written, derived);
    let resident = store.get(root).unwrap();
    assert_eq!(
        resident.log.history_format(),
        Some(cookie_agent_protocol::HISTORY_FORMAT)
    );
    assert!(matches!(
        resident.log.events().last().unwrap().payload,
        EventPayload::HistoryFormatRaised { history_format }
            if history_format == cookie_agent_protocol::HISTORY_FORMAT
    ));
    let raised = log_bytes(&store, root);
    assert!(raised.starts_with(&log), "the marker is appended");
    drop(store);

    // Raised once: the next adoption reads the file and appends nothing.
    let store = store_in(&temporary);
    store.open_for_write(root).expect("an adoption");
    store
        .update_settings(root, |settings| {
            settings.permission_mode = Some(PermissionMode::Ask);
        })
        .expect("a mode");
    assert_eq!(log_bytes(&store, root), raised);
    drop(store);
    let store = store_in(&temporary);
    assert_eq!(
        store.get(root).unwrap().settings().permission_mode,
        Some(PermissionMode::Ask)
    );
}

#[test]
fn a_store_that_does_not_own_the_tree_reads_the_file_and_changes_nothing() {
    let temporary = private_tempdir();
    let owner = store_in(&temporary);
    let session = persist_test_session(&owner);
    change_everything(&owner, session);
    let written = file(&owner, session).unwrap();

    let other = store_in(&temporary);
    assert_eq!(other.get(session).unwrap().settings(), &written);
    assert!(matches!(
        other.update_settings(session, |settings| settings.model = None),
        Err(SessionError::SessionLocked(id)) if id == session
    ));
    assert_eq!(file(&owner, session).unwrap(), written);
}

#[test]
fn an_archive_keeps_the_file_and_a_damaged_one_fails_the_load() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let session = persist_test_session(&store);
    change_everything(&store, session);
    let written = file(&store, session).unwrap();
    store.evict(session).unwrap();
    let member = super::super::ArchivedMember {
        summary: store.summary(session).expect("summary"),
        result: None,
        terminal_runs: BTreeMap::new(),
    };
    store
        .archive_root(session, vec![member])
        .expect("an archive");
    store.unarchive(session).expect("an unarchive");
    assert_eq!(file(&store, session).unwrap(), written);
    assert_eq!(store.get(session).unwrap().settings(), &written);
    drop(store);

    let store = store_in(&temporary);
    // The test-only check folds the log again, and would fail first.
    crate::session::skip_reference_fold();
    fs::write(folder(&store, session).join(SETTINGS_FILE), b"{").unwrap();
    assert!(matches!(store.get(session), Err(SessionError::Json { .. })));
}

#[test]
fn a_current_layout_of_format_eight_is_stamped_without_touching_a_log() {
    let temporary = private_tempdir();
    let store = store_in(&temporary);
    let session = persist_test_session(&store);
    let log = log_bytes(&store, session);
    drop(store);
    let marker = temporary
        .path()
        .join("data")
        .join(SESSIONS_ROOT_DIR)
        .join(LAYOUT_MARKER_FILE);
    let mut layout: serde_json::Value =
        serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    layout["history_format"] = serde_json::json!(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT);
    fs::write(&marker, serde_json::to_vec(&layout).unwrap()).unwrap();

    let store = store_in(&temporary);
    let layout: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    assert_eq!(
        layout["history_format"],
        serde_json::json!(cookie_agent_protocol::HISTORY_FORMAT)
    );
    assert_eq!(log_bytes(&store, session), log);
}
