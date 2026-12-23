use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

use cookie_agent_protocol::{
    AgentId, AgentMode, AgentRevision, AttemptId, CatalogRevision, ClientRunId, EventPayload,
    InternalAgentBackend, InternalAgentFailure, InternalAgentInvocationId, InternalAgentKind,
    InternalAgentRunId, InvocationId, ModelFinishReason, ModelRevision, PersistedModelTurn,
    ProviderStateRevision, RecipeRegistryRevision, RunId, RuntimeRevision, SafeCode,
    SafeDisplayText, SafeErrorMessage, SafeInternalAgentCall, SafeInternalAgentResult, SessionId,
    SessionOrigin, SessionPermissionOverlay, SessionTitle, SessionTitleChange, Sha256Digest,
    ToolCallId, Usage,
};
use cookie_agent_protocol::{GoalStatus, SessionStatus, WaitingOn};

use crate::ownership::owner_lock_path;

use super::{
    EVENTS_FILE, IndexedChild, SESSION_META_FILE, SESSIONS_ROOT_DIR, SUBAGENT_INDEX_FILE,
    SUBAGENT_INDEX_VERSION, SUBAGENTS_DIR, SessionError, SessionStore, SessionSummary,
    SubagentIndex, TREE_LOAD_RACES, TreeLoadObserver, TreeLoadProducts, TreeLoadStatus, meta_path,
    projection,
};

#[cfg(unix)]
use super::LAYOUT_MARKER_FILE;

/// The folder of the root `id` in the store under `data_root`.
fn root_dir(data_root: &Path, id: SessionId) -> std::path::PathBuf {
    super::root_dir_in(&data_root.join(SESSIONS_ROOT_DIR), id)
}

fn private_tempdir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("temporary root");
    #[cfg(unix)]
    {
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
            .expect("private temporary root");
    }
    #[cfg(windows)]
    {
        fs::remove_dir(directory.path()).expect("remove ordinary temp directory");
        cookie_agent_models::secure_store::SecureDirectory::open(directory.path())
            .expect("private temporary root");
    }
    directory
}

fn create_private_test_dir_all(path: &Path) {
    #[cfg(unix)]
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path).expect("private test directory");
    }
    #[cfg(windows)]
    cookie_agent_models::secure_store::create_windows_private_dir_all(path)
        .expect("private test directory");
}

fn write_private_test_file(path: &Path, contents: impl AsRef<[u8]>) {
    #[cfg(unix)]
    {
        use std::io::Write as _;

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .expect("private test file");
        file.write_all(contents.as_ref())
            .expect("write private test file");
    }
    #[cfg(windows)]
    {
        use std::io::Write as _;

        let mut file = cookie_agent_models::secure_store::create_windows_private_file(path)
            .expect("private test file");
        file.write_all(contents.as_ref())
            .expect("write private test file");
    }
}

fn persist_test_session(store: &SessionStore) -> SessionId {
    persist_test_session_with_origin(store, SessionOrigin::Root)
}

/// Creates and durably publishes a session carrying `origin`. Delegated
/// origins land under the root's `subagents/` directory (§2.2).
fn persist_test_session_with_origin(store: &SessionStore, origin: SessionOrigin) -> SessionId {
    persist_test_session_with_id(store, SessionId::new_v7(), origin)
}

/// [`persist_test_session_with_origin`] for a session of a chosen id.
fn persist_test_session_with_id(
    store: &SessionStore,
    session_id: SessionId,
    origin: SessionOrigin,
) -> SessionId {
    let agent = crate::test_support::agent_snapshot("test", AgentMode::Primary);
    let selection = crate::test_support::run_selection("test");
    let binding = agent.fallback_chain[0].decode().expect("test binding");
    let revision = |label: char| format!("sha256:{}", label.to_string().repeat(64));
    let runtime_revision = RuntimeRevision::new(revision('1')).unwrap();
    let catalog_revision = CatalogRevision::new(revision('2')).unwrap();
    let provider_state_revision = ProviderStateRevision::new(revision('3')).unwrap();
    let model_revision = ModelRevision::new(revision('4')).unwrap();
    let agent_revision = AgentRevision::new(revision('5')).unwrap();
    let recipe_registry_revision = RecipeRegistryRevision::new(revision('6')).unwrap();
    store
        .create(
            session_id,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionCreated {
                delegation_ceiling: None,
                inherited_models: Vec::new(),
                cron: None,
                webhook: None,
                history_format: cookie_agent_protocol::HISTORY_FORMAT,
                short_id: "test_00000000".into(),
                origin,
                cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
                creation_selection: selection.clone(),
                creation_agent: Some(Box::new(agent.clone())),
                revisions: cookie_agent_protocol::RuntimeRevisions {
                    runtime_revision: runtime_revision.clone(),
                    catalog_revision: catalog_revision.clone(),
                    provider_state_revision: provider_state_revision.clone(),
                    model_revision: model_revision.clone(),
                    agent_revision: agent_revision.clone(),
                    recipe_registry_revision: recipe_registry_revision.clone(),
                    manifest_revision: binding.manifest_revision.clone(),
                },
            },
        )
        .unwrap();
    let run_id = RunId::new_v7();
    store
        .append(
            session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::RunStarted {
                client_run_id: ClientRunId::new("private-session-test").unwrap(),
                selection,
                agent: Some(Box::new(agent)),
                revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                    runtime_revision,
                    catalog_revision,
                    provider_state_revision,
                    model_revision,
                    agent_revision,
                    recipe_registry_revision,
                    manifest_revision: binding.manifest_revision.clone(),
                }),
                internal_agents: crate::test_support::internal_agent_definitions(),
                input_through_seq: 1,
            },
        )
        .unwrap();
    store
        .append(
            session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputSubmitted {
                content: "persist me".into(),
                client_input_id: None,
            },
        )
        .unwrap();
    session_id
}

fn create_buffered_test_session(store: &SessionStore) -> SessionId {
    let session_id = SessionId::new_v7();
    let agent = crate::test_support::agent_snapshot("test", AgentMode::Primary);
    let selection = crate::test_support::run_selection("test");
    let binding = agent.fallback_chain[0].decode().expect("test binding");
    let revision = |label: char| format!("sha256:{}", label.to_string().repeat(64));
    store
        .create(
            session_id,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::SessionCreated {
                delegation_ceiling: None,
                inherited_models: Vec::new(),
                cron: None,
                webhook: None,
                history_format: cookie_agent_protocol::HISTORY_FORMAT,
                short_id: "test_00000000".into(),
                origin: SessionOrigin::Root,
                cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
                creation_selection: selection,
                creation_agent: Some(Box::new(agent)),
                revisions: cookie_agent_protocol::RuntimeRevisions {
                    runtime_revision: RuntimeRevision::new(revision('1')).unwrap(),
                    catalog_revision: CatalogRevision::new(revision('2')).unwrap(),
                    provider_state_revision: ProviderStateRevision::new(revision('3')).unwrap(),
                    model_revision: ModelRevision::new(revision('4')).unwrap(),
                    agent_revision: AgentRevision::new(revision('5')).unwrap(),
                    recipe_registry_revision: RecipeRegistryRevision::new(revision('6')).unwrap(),
                    manifest_revision: binding.manifest_revision,
                },
            },
        )
        .expect("create buffered session");
    session_id
}

#[test]
fn ownership_is_acquired_on_write_open_and_released_with_the_store() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    assert!(owner_lock_path(&owner.session_dir(session_id)).is_file());
    let stale_log = owner.get(session_id).expect("owned projection").log.clone();
    let (authorized, release_append) = stale_log.install_append_authorization_hook_for_test();
    let appending = thread::spawn(move || {
        stale_log.append(
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputQueueVoided {},
        )
    });
    authorized
        .recv()
        .expect("append passed initial authorization");

    assert_eq!(Arc::strong_count(&owner), 1);
    drop(owner);
    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    observer
        .open_for_write(session_id)
        .expect("adopt after owner drops");
    assert!(observer.is_owned(session_id));
    release_append.send(()).expect("release stale append");
    assert!(matches!(
        appending.join().expect("stale append thread"),
        Err(crate::events::EventLogError::ReadOnly(_))
    ));
}

#[test]
fn ownership_release_does_not_wait_for_store_drop() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    let stale_log = owner.get(session_id).expect("owned projection").log.clone();

    owner.release_ownership();
    owner.release_ownership();

    assert!(!owner.is_owned(session_id));
    assert!(matches!(
        owner.append(
            session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputQueueVoided {},
        ),
        Err(SessionError::StoreClosed)
    ));
    assert!(matches!(
        stale_log.append(
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputQueueVoided {},
        ),
        Err(crate::events::EventLogError::ReadOnly(_))
    ));
    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    observer
        .open_for_write(session_id)
        .expect("adopt after explicit ownership release");
}

#[test]
fn ownership_release_waits_for_an_append_that_already_won_serialization() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    let log = owner.get(session_id).expect("owned projection").log.clone();
    let (authorized, release_append) = log.install_append_authorization_hook_for_test();
    let append_store = Arc::clone(&owner);
    let appending = thread::spawn(move || {
        append_store.append(
            session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputQueueVoided {},
        )
    });
    authorized.recv().expect("append passed authorization");

    let release_store = Arc::clone(&owner);
    let (released, release_observed) = mpsc::channel();
    let releasing = thread::spawn(move || {
        release_store.release_ownership();
        released.send(()).expect("report ownership release");
    });
    assert!(matches!(
        release_observed.recv_timeout(std::time::Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    assert!(matches!(
        observer.open_for_write(session_id),
        Err(SessionError::SessionLocked(id)) if id == session_id
    ));

    release_append.send(()).expect("release append");
    appending
        .join()
        .expect("append thread")
        .expect("append wins");
    release_observed
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("ownership releases after append");
    releasing.join().expect("release thread");
    observer
        .open_for_write(session_id)
        .expect("adopt after append and release");
}

/// A commit point's sync runs outside every store lock: while it is held,
/// another session appends and is evicted, and the same session appends a
/// record that rides along. Neither of the session's records is published
/// before the sync ends; then both are, in append order.
#[test]
fn a_blocked_sync_holds_no_lock_and_holds_back_later_publications() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let blocked = persist_test_session(&store);
    let other = persist_test_session(&store);
    let attempt = start_test_attempt(&store, blocked);
    let other_attempt = start_test_attempt(&store, other);
    let (_, tail) = store
        .subscribe_events(blocked, None, None, None, Some(super::TailOwner(1)))
        .expect("subscribe");
    let mut tail = tail.expect("a live tail");
    let log = store.get(blocked).expect("blocked projection").log.clone();
    let tip = log.physical_tip_seq();
    let (syncing, release_sync) = log.install_sync_hook_for_test();
    let append_store = Arc::clone(&store);
    let appending = thread::spawn(move || {
        append_store
            .append(
                blocked,
                Some(attempt.run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputAdmitted {
                    content: "steer".into(),
                    client_input_id: None,
                },
            )
            .expect("append commit point")
            .seq
    });
    syncing.recv().expect("append reached its sync");
    assert_eq!(log.physical_tip_seq(), tip + 1, "written before its sync");

    // Another session appends and is evicted while the sync is held.
    let appended = append_test_in_run_record(&store, other, &other_attempt);
    assert_eq!(store.get(other).unwrap().meta.last_event_seq, appended.seq);
    assert!(store.evict(other).expect("evict"));

    // The same session appends a record that rides along.
    let riding = append_test_in_run_record(&store, blocked, &attempt);
    assert!(
        tail.try_recv().is_err(),
        "nothing is published before the commit point's sync"
    );

    release_sync.send(()).expect("release sync");
    let seq = appending.join().expect("append thread");
    let published = std::iter::from_fn(|| tail.try_recv().ok())
        .filter_map(|message| match message {
            cookie_agent_protocol::EventSubscriptionMessage::Event { event } => Some(event.seq),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(published, [seq, riding.seq]);
    assert_eq!(store.get(blocked).unwrap().meta.last_event_seq, riding.seq);
}

/// The user's own input is acknowledged once written: the append returns
/// and the record publishes while its sync is still held, and the sync
/// then runs in the background.
#[test]
fn an_acknowledged_append_returns_and_publishes_before_its_sync() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let session = persist_test_session(&store);
    let attempt = start_test_attempt(&store, session);
    let (_, tail) = store
        .subscribe_events(session, None, None, None, Some(super::TailOwner(1)))
        .expect("subscribe");
    let mut tail = tail.expect("a live tail");
    let log = store.get(session).expect("projection").log.clone();
    let syncs = log.syncs_for_test();
    let (syncing, release_sync) = log.install_sync_hook_for_test();
    let appended = store
        .append_acknowledged(
            session,
            Some(attempt.run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputAdmitted {
                content: "steer".into(),
                client_input_id: None,
            },
        )
        .expect("acknowledged append");
    assert!(matches!(
        tail.try_recv(),
        Ok(cookie_agent_protocol::EventSubscriptionMessage::Event { event }) if event.seq == appended.seq
    ));
    syncing
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the background sync started");
    assert_eq!(log.syncs_for_test(), syncs, "the sync is still held");
    release_sync.send(()).expect("release sync");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while log.syncs_for_test() == syncs {
        assert!(
            std::time::Instant::now() < deadline,
            "the background sync ran"
        );
        thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A record a reader's page already held is not sent to its tail again
/// when its publication comes after the registration.
#[test]
fn a_tail_registered_during_a_sync_skips_what_its_page_held() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let session = persist_test_session(&store);
    let attempt = start_test_attempt(&store, session);
    let log = store.get(session).expect("projection").log.clone();
    let (syncing, release_sync) = log.install_sync_hook_for_test();
    let append_store = Arc::clone(&store);
    let appending = thread::spawn(move || {
        append_store
            .append(
                session,
                Some(attempt.run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::UserInputAdmitted {
                    content: "steer".into(),
                    client_input_id: None,
                },
            )
            .expect("append commit point")
            .seq
    });
    syncing.recv().expect("append reached its sync");
    let (page, tail) = store
        .subscribe_events(session, None, None, None, Some(super::TailOwner(1)))
        .expect("subscribe");
    let mut tail = tail.expect("a live tail");
    let held = page.events.last().expect("a page").seq;
    release_sync.send(()).expect("release sync");
    let seq = appending.join().expect("append thread");
    assert_eq!(held, seq, "the page held the record being synced");
    assert!(tail.try_recv().is_err(), "not sent to the tail again");
    let riding = append_test_in_run_record(&store, session, &attempt);
    assert!(matches!(
        tail.try_recv(),
        Ok(cookie_agent_protocol::EventSubscriptionMessage::Event { event }) if event.seq == riding.seq
    ));
}

#[test]
fn eviction_retains_ownership_and_reopens_for_the_owner() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    assert!(owner.evict(session_id).expect("evict owned session"));
    assert!(!owner.is_resident(session_id));

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    let snapshot = observer.get(session_id).expect("read-only snapshot");
    assert!(matches!(
        snapshot.log.append(
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputQueueVoided {},
        ),
        Err(crate::events::EventLogError::ReadOnly(_))
    ));
    assert!(matches!(
        observer.open_for_write(session_id),
        Err(SessionError::SessionLocked(id)) if id == session_id
    ));
    owner
        .open_for_write(session_id)
        .expect("owner reopens after eviction");
}

#[test]
fn foreign_snapshot_preserves_torn_tail_until_owned_adoption() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    let event_path = owner.session_dir(session_id).join("events.jsonl");
    let mut bytes = fs::read(&event_path).expect("read event log");
    bytes.extend_from_slice(b"{\"torn\"");
    fs::write(&event_path, &bytes).expect("write torn tail");

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    observer.get(session_id).expect("read foreign snapshot");
    assert_eq!(fs::read(&event_path).expect("tail remains"), bytes);
    assert!(matches!(
        observer.open_for_write(session_id),
        Err(SessionError::SessionLocked(id)) if id == session_id
    ));

    drop(owner);
    observer.open_for_write(session_id).expect("adopt torn log");
    assert_ne!(fs::read(&event_path).expect("tail truncated"), bytes);
    assert!(
        fs::read(&event_path)
            .expect("read repaired log")
            .ends_with(b"\n")
    );
}

#[test]
fn foreign_get_parses_an_unchanged_log_once() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    let observer = SessionStore::open(&data, &cwd).expect("observer store");

    let first = observer.get(session_id).expect("first foreign read");
    let opens = observer.log_open_count(session_id);
    let second = observer.get(session_id).expect("second foreign read");
    assert_eq!(observer.log_open_count(session_id), opens, "unchanged log");
    assert!(Arc::ptr_eq(&first.log, &second.log));

    let tip = first.meta.last_event_seq;
    owner
        .append(
            session_id,
            None,
            fuzz_origin(),
            EventPayload::SessionPermissionOverlaySet {
                overlay: SessionPermissionOverlay::default(),
            },
        )
        .expect("owner append");
    let refreshed = observer.get(session_id).expect("read after append");
    assert_eq!(
        observer.log_open_count(session_id),
        opens + 1,
        "changed log"
    );
    assert_eq!(refreshed.meta.last_event_seq, tip + 1);
}

/// Readers that find a log unparsed wait for one parse of it instead of each
/// parsing it.
#[test]
fn readers_at_once_parse_a_cold_log_once() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    for index in 0..200 {
        append_title(&owner, session_id, &format!("title {index}"));
    }
    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    let readers = 8;
    let start = std::sync::Barrier::new(readers);
    let logs = std::thread::scope(|scope| {
        let handles = (0..readers)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    observer.readable_log(session_id).expect("a read")
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a reader"))
            .collect::<Vec<_>>()
    });
    assert_eq!(observer.log_open_count(session_id), 1);
    assert!(logs.iter().all(|log| Arc::ptr_eq(log, &logs[0])));
    assert!(observer.read_only_parses.lock().expect("gates").is_empty());
}

#[test]
fn reviewer_permissions_and_suggestion_presets_reopen_without_changing_rule_epoch() {
    use cookie_agent_protocol::{
        ApprovalId, PermissionAction, PermissionRuleKey, PermissionRuleSuggestion,
        ReviewerPermissionAttribution, ReviewerPermissionRule, RuntimeId, WildcardPattern,
    };
    let temp = private_tempdir();
    let cwd = temp.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temp.path().join("data");
    let store = SessionStore::open(&data, &cwd).unwrap();
    let session = persist_test_session(&store);
    let key = PermissionRuleKey {
        action: PermissionAction::WRITE,
        runtime: Some(RuntimeId::new("labpc").unwrap()),
        resource: WildcardPattern::new("/tmp/*").unwrap(),
    };
    let rules = vec![ReviewerPermissionRule {
        key: key.clone(),
        attribution: ReviewerPermissionAttribution {
            approval_id: ApprovalId::new_v7(),
            reason: "The user asked for scratch output here.".into(),
        },
    }];
    let epoch = store
        .update_settings(session, |settings| {
            settings.permission_overlay.reviewer_rules = rules.clone();
        })
        .unwrap()
        .overlay_revision;
    let suggestions = vec![PermissionRuleSuggestion { key, enabled: true }];
    let written = store
        .update_settings(session, |settings| {
            settings.permission_overlay.suggestions = suggestions.clone();
        })
        .unwrap();
    assert_eq!(written.overlay_revision, epoch);
    assert!(written.revision > epoch);
    let expected = SessionPermissionOverlay {
        reviewer_rules: rules,
        suggestions,
        ..Default::default()
    };
    let check = |store: &SessionStore| {
        let session = store.get(session).unwrap();
        assert_eq!(session.permission_overlay, expected);
        assert_eq!(session.settings().overlay_revision, epoch);
    };
    check(&store);
    drop(store);
    check(&SessionStore::open(&data, &cwd).unwrap());
}

/// Resuming a cold root parses its log once: the tree load's read is taken
/// over by the adoption that follows it.
#[test]
fn resuming_a_cold_root_parses_its_log_once() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    let expected = owner.get(session_id).expect("owned").log.events();
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let parses = || crate::events::EVENT_LOG_PARSES.with(std::cell::Cell::get);
    let before = parses();
    let resumed = store.open_for_write(session_id).expect("resume");
    assert_eq!(
        parses() - before,
        1,
        "one parse serves the load and the adoption"
    );
    assert_eq!(resumed.log.events(), expected);
    append_title(&store, session_id, "after resume");
    assert_eq!(
        crate::events::EventLog::open_read_only(
            store.session_dir(session_id).join(EVENTS_FILE),
            session_id
        )
        .expect("log reads back")
        .events()
        .len(),
        expected.len() + 1
    );
}

#[test]
fn failed_adoption_is_unobservable_and_retryable() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    assert_eq!(Arc::strong_count(&owner), 1);
    drop(owner);

    let first = SessionStore::open(&data, &cwd).expect("first adopter");
    assert_eq!(
        first.begin_write(session_id).unwrap(),
        super::WriteOpen::Adopting
    );
    assert!(!first.is_owned(session_id));
    assert!(matches!(
        first.append(
            session_id,
            None,
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::UserInputQueueVoided {},
        ),
        Err(SessionError::SessionLocked(id)) if id == session_id
    ));
    first.rollback_adoption(session_id);

    let second = SessionStore::open(&data, &cwd).expect("second adopter");
    assert_eq!(
        second.begin_write(session_id).unwrap(),
        super::WriteOpen::Adopting
    );
    second.commit_adoption(session_id).expect("commit retry");
    assert!(second.is_owned(session_id));
}

#[test]
fn concurrent_adoption_has_one_winner() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    drop(owner);
    let stores = [
        SessionStore::open(&data, &cwd).expect("first contender"),
        SessionStore::open(&data, &cwd).expect("second contender"),
    ];
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let threads = stores.clone().map(|store| {
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            match store.begin_write(session_id) {
                Ok(super::WriteOpen::Adopting) => {
                    store.commit_adoption(session_id).expect("commit winner");
                    true
                }
                Err(SessionError::SessionLocked(id)) if id == session_id => false,
                result => panic!("unexpected adoption result: {result:?}"),
            }
        })
    });
    barrier.wait();
    let winners = threads
        .into_iter()
        .map(|thread| usize::from(thread.join().expect("adoption contender")))
        .sum::<usize>();
    assert_eq!(winners, 1);
}

/// Every ownership-lock artifact under `directory`, in *either* platform
/// layout. Both are searched on both platforms on purpose: the point of the
/// tree-scoped lock is that a child leaves neither behind.
fn owner_lock_artifacts(directory: &Path) -> Vec<std::path::PathBuf> {
    fn walk(directory: &Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "owner.lock" || name.ends_with(".owner.lock") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(directory, &mut found);
    found.sort();
    found
}

/// Creates a root with a child and a grandchild, all published.
fn persist_test_tree(store: &SessionStore) -> (SessionId, SessionId, SessionId) {
    let root = persist_test_session(store);
    let child = persist_test_session_with_origin(store, delegated_origin(root, root, 1));
    let grandchild = persist_test_session_with_origin(store, delegated_origin(root, child, 2));
    (root, child, grandchild)
}

/// (a) Locks are per tree. Publishing children under an owned root adds no
/// lock anywhere below it — no `owner.lock` and no `<id>.owner.lock` — and the
/// whole work dir still holds exactly the root's one lock.
#[test]
fn publishing_a_child_writes_no_lock_under_the_root() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("owner store");
    let (root, child, grandchild) = persist_test_tree(&store);

    let root_lock = owner_lock_path(&store.session_dir(root));
    assert!(root_lock.is_file(), "the tree keeps the root's lock");
    assert!(
        owner_lock_artifacts(&store.root_dir(root).join(SUBAGENTS_DIR)).is_empty(),
        "no lock of any layout is filed under subagents/"
    );
    assert_eq!(
        owner_lock_artifacts(store.sessions_dir_path()),
        vec![root_lock],
        "the tree is guarded by exactly one lock"
    );
    assert!(store.is_owned(child) && store.is_owned(grandchild));
}

/// (b) A foreign root locks its whole tree: another store may neither write a
/// child of it nor adopt the root, though reading stays legal.
#[test]
fn a_foreign_root_refuses_every_session_in_its_tree() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let (root, child, grandchild) = persist_test_tree(&owner);

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    observer
        .get(child)
        .expect("reading a foreign child is legal");
    for id in [child, grandchild, root] {
        assert!(
            matches!(observer.open_for_write(id), Err(SessionError::SessionLocked(locked)) if locked == id),
            "session {id} of a foreign tree must not be writable"
        );
        assert!(!observer.is_owned(id));
    }
}

/// (c) Adopting a child takes the *root's* lock, once, for the whole tree.
/// That does not make the root writable — it reconciles through its own
/// adoption — and that adoption takes no second lock.
#[test]
fn adopting_a_child_takes_the_root_lock_for_the_whole_tree() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let (root, child, grandchild) = persist_test_tree(&owner);
    assert_eq!(Arc::strong_count(&owner), 1);
    drop(owner);

    let adopter = SessionStore::open(&data, &cwd).expect("adopter store");
    adopter.open_for_write(child).expect("adopt the child");
    let root_lock = owner_lock_path(&adopter.session_dir(root));
    assert_eq!(
        owner_lock_artifacts(adopter.sessions_dir_path()),
        vec![root_lock.clone()],
        "adopting through a child takes the root's lock and nothing else"
    );
    assert!(adopter.is_owned(child));
    assert!(
        !adopter.is_owned(root),
        "holding the tree is not adopting the root"
    );

    adopter
        .open_for_write(root)
        .expect("adopt the root of a tree already held");
    assert!(adopter.is_owned(root));
    adopter
        .open_for_write(grandchild)
        .expect("adopt a sibling branch of the same tree");
    assert_eq!(
        owner_lock_artifacts(adopter.sessions_dir_path()),
        vec![root_lock],
        "no adoption in a held tree takes a second lock"
    );
}

/// (d) Dropping the owning store releases the whole tree, so another store can
/// adopt any session in it.
#[test]
fn dropping_the_owning_store_frees_the_whole_tree() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let (root, child, _) = persist_test_tree(&owner);

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    assert!(matches!(
        observer.open_for_write(child),
        Err(SessionError::SessionLocked(id)) if id == child
    ));

    assert_eq!(Arc::strong_count(&owner), 1);
    drop(owner);

    observer
        .open_for_write(child)
        .expect("adopt the child of a released tree");
    observer
        .open_for_write(root)
        .expect("adopt the root of a released tree");
    assert!(observer.is_owned(child) && observer.is_owned(root));
}

/// (e) Per-child locks an older build wrote are never consulted, and the tree's
/// load pass removes them.
#[test]
fn legacy_child_lock_files_are_swept_and_never_consulted() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let (root, child, _) = persist_test_tree(&owner);
    let subagents = owner.root_dir(root).join(SUBAGENTS_DIR);
    assert_eq!(Arc::strong_count(&owner), 1);
    drop(owner);

    // Both layouts an older build could have left behind, planted together.
    let legacy_inside = subagents.join(child.to_string()).join("owner.lock");
    let legacy_sidecar = subagents.join(format!("{child}.owner.lock"));
    write_private_test_file(&legacy_inside, []);
    write_private_test_file(&legacy_sidecar, []);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    store.load_tree(root).expect("complete the tree");

    assert!(!legacy_inside.exists(), "the load swept the legacy lock");
    assert!(
        !legacy_sidecar.exists(),
        "the load swept the legacy sidecar"
    );
    store
        .open_for_write(child)
        .expect("a legacy child lock never gated adoption");
    assert_eq!(
        owner_lock_artifacts(store.sessions_dir_path()),
        vec![owner_lock_path(&store.session_dir(root))],
        "only the root's lock survives"
    );
}

#[test]
fn buffered_publish_is_locked_before_the_directory_becomes_visible() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let creator = SessionStore::open(&data, &cwd).expect("creator store");
    let session_id = create_buffered_test_session(&creator);
    let (reached, release) = creator.install_publish_hook_for_test();
    let publishing = {
        let creator = Arc::clone(&creator);
        thread::spawn(move || creator.persist_buffered_session(session_id))
    };
    assert_eq!(
        reached.recv().expect("publisher acquired ownership lock"),
        session_id
    );

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    assert!(matches!(observer.get(session_id), Err(SessionError::Missing(id)) if id == session_id));
    release.send(()).expect("release publisher");
    publishing
        .join()
        .expect("publisher thread")
        .expect("publish session");
    assert!(matches!(
        observer.open_for_write(session_id),
        Err(SessionError::SessionLocked(id)) if id == session_id
    ));
}

#[test]
fn fork_publish_is_locked_before_the_directory_becomes_visible() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let creator = SessionStore::open(&data, &cwd).expect("creator store");
    let source_id = persist_test_session(&creator);
    let through_seq = creator
        .get(source_id)
        .expect("source projection")
        .log
        .events()
        .into_iter()
        .find(|event| matches!(event.payload, EventPayload::UserInputSubmitted { .. }))
        .expect("source user input")
        .seq;
    let (reached, release) = creator.install_publish_hook_for_test();
    let publishing = {
        let creator = Arc::clone(&creator);
        thread::spawn(move || {
            creator.fork(
                source_id,
                through_seq,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            )
        })
    };
    let fork_id = reached.recv().expect("fork acquired ownership lock");

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    assert!(matches!(observer.get(fork_id), Err(SessionError::Missing(id)) if id == fork_id));
    release.send(()).expect("release fork publisher");
    assert_eq!(
        publishing
            .join()
            .expect("fork publisher thread")
            .expect("publish fork"),
        fork_id
    );
    assert!(matches!(
        observer.open_for_write(fork_id),
        Err(SessionError::SessionLocked(id)) if id == fork_id
    ));
}

#[test]
fn metadata_cache_reads_never_observe_partial_replacements() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("session store");
    let session_id = persist_test_session(&store);
    let session_dir = store.session_dir(session_id);
    let cache_path = meta_path(&session_dir);
    let event_path = session_dir.join("events.jsonl");
    let meta = store.get(session_id).expect("projection").meta.clone();
    // The replacement window is short, so a low iteration count hides a
    // non-atomic replace. Windows CI reproduced the spurious `NotFound` within a
    // few hundred rewrites; 2,000 keeps the reader inside the window long enough
    // to fail loudly rather than flake.
    const REPLACEMENTS: usize = 2_000;
    let writer = thread::spawn({
        let cache_path = cache_path.clone();
        let meta = meta.clone();
        move || {
            for _ in 0..REPLACEMENTS {
                super::write_cache(&cache_path, &meta, super::CacheSync::Atomic)
                    .expect("replace metadata cache");
            }
        }
    });
    for _ in 0..REPLACEMENTS {
        match super::read_cache(&cache_path, &event_path) {
            Ok(read) => assert_eq!(read.session_id, session_id),
            Err(SessionError::Io { path, source })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                panic!(
                    "metadata cache at {} vanished mid-replacement: {source}",
                    path.display()
                )
            }
            Err(error) => panic!("read of a replaced metadata cache failed: {error}"),
        }
    }
    writer.join().expect("metadata writer");
}

/// A root directory without a `metadata` cache is a transient discovery state,
/// not a fault: `<root>/subagents/` exists on its own whenever a child publishes
/// before its root, and the same shape appears mid-merge in
/// `publish_prepared_dir`. Listing must skip it and pick the root up once its
/// metadata lands.
#[test]
fn bare_root_scaffolds_are_skipped_until_their_metadata_exists() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    drop(owner);

    // A root whose only content is the child scaffold, never published further.
    let orphan_id = SessionId::new_v7();
    let orphan_dir = root_dir(&data, orphan_id);
    create_private_test_dir_all(&orphan_dir.join(SUBAGENTS_DIR));

    let scaffolded = SessionStore::open(&data, &cwd).expect("store opens over a bare scaffold");
    let listed = scaffolded
        .list_roots()
        .into_iter()
        .map(|meta| meta.session_id)
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        vec![session_id],
        "the listing holds the journaled root and no bare scaffold"
    );
    assert!(
        scaffolded.get(orphan_id).is_err(),
        "a scaffold without an event log is not a loadable session"
    );
}

/// The journals' months a listing holds in memory are read again once
/// another process appended to them (tree-local B4).
#[test]
fn listing_reflects_entries_another_process_journaled() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let session_id = persist_test_session(&owner);
    drop(owner);

    let observer = SessionStore::open(&data, &cwd).expect("observer store");
    assert_eq!(observer.list_roots().len(), 1);
    let writer = SessionStore::open(&data, &cwd).expect("writer store");
    writer.open_for_write(session_id).expect("adopt the tree");
    append_title(&writer, session_id, "changed elsewhere");
    drop(writer);

    let listed = observer
        .list_roots()
        .into_iter()
        .find(|meta| meta.session_id == session_id)
        .expect("listed root");
    assert_eq!(
        listed.title.as_ref().map(|title| title.as_str().to_owned()),
        Some("changed elsewhere".to_owned())
    );
    assert_eq!(
        observer.log_open_count(session_id),
        0,
        "listing read no log"
    );
}

/// Tree-local C6: one tree load reads every log in the tree exactly once, the
/// root's included, and later tree reads are answered from what it folded.
#[test]
fn a_tree_load_reads_each_log_in_the_tree_once() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let grandchild = persist_test_session_with_origin(&owner, delegated_origin(root, child, 2));
    let other_root = persist_test_session(&owner);
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    store.ensure_tree_for(child).expect("load through a child");
    for session in [root, child, grandchild] {
        assert_eq!(store.log_open_count(session), 1, "{session}");
    }
    assert_eq!(
        store.log_open_count(other_root),
        0,
        "another tree is never read"
    );
    assert_eq!(store.tree_summaries(root).expect("tree").len(), 3);
    store.summary(root).expect("root summary");
    for session in [root, child, grandchild] {
        assert_eq!(store.log_open_count(session), 1, "{session} read again");
    }
}

/// Builds a delegated origin filed under `root`, nested below `parent`.
fn delegated_origin(root: SessionId, parent: SessionId, depth: u32) -> SessionOrigin {
    SessionOrigin::Delegated {
        root_session_id: root,
        parent_session_id: parent,
        parent_run_id: RunId::new_v7(),
        parent_tool_call_id: ToolCallId::new_v7(),
        invocation_id: InvocationId::new_v7(),
        depth,
    }
}

#[test]
fn message_time_counts_the_user_send_not_queue_delivery() {
    let fixtures = private_tempdir();
    let store = SessionStore::open(fixtures.path(), fixtures.path()).expect("store");
    let session = persist_test_session(&store);
    let events = store.get(session).expect("fixture").log.events();
    let mut folds = super::ProjectionFolds::of_creation(&events[0], None).expect("creation");
    let mut user_run = events[1].clone();
    user_run.origin = Some(cookie_agent_protocol::EventOrigin::new("client:tui").unwrap());
    assert!(folds.observe_read(&user_run));
    assert_eq!(folds.meta.last_incoming_message, Some(user_run.timestamp));
    let queued = cookie_agent_protocol::StoredEvent {
        origin: user_run.origin.clone(),
        run_id: None,
        seq: 3,
        timestamp: "2026-12-08T10:00:00Z".parse().unwrap(),
        payload: EventPayload::UserInputQueued {
            content: "next".into(),
            selection: folds.meta.creation_selection.clone(),
            client_run_id: ClientRunId::new("next").unwrap(),
        },
        ..user_run.clone()
    };
    assert!(folds.observe_read(&queued));
    assert_eq!(folds.meta.last_incoming_message, Some(queued.timestamp));

    let mut drained = user_run;
    drained.seq = 4;
    drained.run_id = Some(RunId::new_v7());
    drained.timestamp = "2026-12-08T10:01:00Z".parse().unwrap();
    let EventPayload::RunStarted { client_run_id, .. } = &mut drained.payload else {
        panic!("fixture run start");
    };
    *client_run_id = ClientRunId::new("next").unwrap();
    assert!(folds.observe_read(&drained));
    let delivered = cookie_agent_protocol::StoredEvent {
        payload: EventPayload::UserInputSubmitted {
            content: "next".into(),
            client_input_id: None,
        },
        seq: 5,
        ..drained
    };
    assert!(folds.observe_read(&delivered));
    assert_eq!(folds.meta.last_incoming_message, Some(queued.timestamp));
    assert_eq!(folds.meta.last_activity, delivered.timestamp);
}

#[test]
fn a_child_message_time_counts_only_inbound_parent_mail() {
    use cookie_agent_protocol::{
        ProducerDeliveryMode, ProducerIdempotencyKey, ProducerMessageId, ProducerOwner,
    };

    let fixtures = private_tempdir();
    let store = SessionStore::open(fixtures.path(), fixtures.path()).expect("store");
    let root = persist_test_session(&store);
    let parent = SessionId::new_v7();
    let events = store.get(root).expect("fixture").log.events();
    let mut creation = events[0].clone();
    let EventPayload::SessionCreated { origin, .. } = &mut creation.payload else {
        panic!("fixture creation");
    };
    *origin = delegated_origin(root, parent, 2);
    let mut folds = super::ProjectionFolds::of_creation(&creation, None).expect("creation");
    let mail = |sender, seq, time: &str| cookie_agent_protocol::StoredEvent {
        seq,
        timestamp: time.parse().unwrap(),
        payload: EventPayload::ProducerMessageAccepted {
            message_id: ProducerMessageId::new_v7(),
            producer_owner: ProducerOwner::Agent { session_id: sender },
            mode: ProducerDeliveryMode::Queue,
            idempotency_key: ProducerIdempotencyKey::new(format!("key-{seq}")).unwrap(),
            description: SafeDisplayText::new("Agent message").unwrap(),
            body: "message".into(),
            reminder: None,
            agent_hop: Some(0),
            retained_output: None,
        },
        ..creation.clone()
    };
    let initial = cookie_agent_protocol::StoredEvent {
        origin: Some(cookie_agent_protocol::EventOrigin::new("engine:delegation").unwrap()),
        ..events[1].clone()
    };
    assert!(folds.observe_read(&initial));
    assert_eq!(folds.meta.last_incoming_message, Some(initial.timestamp));
    assert!(folds.observe_read(&mail(root, 3, "2026-12-08T10:01:00Z")));
    assert_eq!(folds.meta.last_incoming_message, Some(initial.timestamp));
    let parent_message = mail(parent, 4, "2026-12-08T10:02:00Z");
    assert!(folds.observe_read(&parent_message));
    assert!(folds.observe_read(&mail(root, 5, "2026-12-08T10:03:00Z")));
    assert_eq!(
        folds.meta.last_incoming_message,
        Some(parent_message.timestamp)
    );
    let next_task = cookie_agent_protocol::StoredEvent {
        seq: 6,
        timestamp: "2026-12-08T10:04:00Z".parse().unwrap(),
        payload: EventPayload::UserInputAdmitted {
            content: "next task".into(),
            client_input_id: None,
        },
        ..initial
    };
    assert!(folds.observe_read(&next_task));
    assert_eq!(folds.meta.last_incoming_message, Some(next_task.timestamp));
}

fn test_user_input_seq(store: &SessionStore, id: SessionId) -> u64 {
    store
        .get(id)
        .expect("session")
        .log
        .events()
        .into_iter()
        .find(|event| matches!(event.payload, EventPayload::UserInputSubmitted { .. }))
        .expect("user input event")
        .seq
}

/// Tree-local sessions B1/B2: opening a store and listing its roots read no
/// event log at all, root or child. With every child event log made
/// unreadable, a reopened store still lists the root from its `metadata`.
#[cfg(unix)]
#[test]
fn startup_discovery_never_reads_child_logs() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let grandchild = persist_test_session_with_origin(&store, delegated_origin(root, child, 2));

    // Both descendants sit one level under the root, whatever their depth.
    let root_dir = store.session_dir(root);
    let child_dir = store.session_dir(child);
    let grandchild_dir = store.session_dir(grandchild);
    assert_eq!(
        child_dir,
        root_dir.join(SUBAGENTS_DIR).join(child.to_string())
    );
    assert_eq!(
        grandchild_dir,
        root_dir.join(SUBAGENTS_DIR).join(grandchild.to_string())
    );
    assert_eq!(store.tree_summaries(root).expect("tree").len(), 3);
    drop(store);

    for directory in [&child_dir, &grandchild_dir] {
        fs::set_permissions(
            directory.join("events.jsonl"),
            fs::Permissions::from_mode(0o000),
        )
        .expect("unreadable child log");
    }

    let observer = SessionStore::open(&data, &cwd).expect("cold observer store");
    // (a) Opening the store and listing read no event log at all: the counts
    // are of `events.jsonl` opens, not of load attempts, so nothing can hide
    // behind a cached flag.
    let listed = observer
        .list_roots()
        .into_iter()
        .map(|meta| meta.session_id)
        .collect::<Vec<_>>();
    assert_eq!(listed, [root], "listing names roots only");
    for session in [root, child, grandchild] {
        assert_eq!(
            observer.log_open_count(session),
            0,
            "listing read {session}"
        );
    }
    assert!(!observer.is_resident(child));
    // Listing *is* a tree use, so it triggers the load and reports the
    // failure instead of serving the pre-load cache (review L14).
    assert!(observer.children(root).is_err());
    assert!(observer.children(child).is_err());
    assert!(
        !observer.is_tree_loaded(root),
        "an unreadable child must not report a loaded tree"
    );
    assert!(
        observer.log_open_count(child) > 0,
        "a listing that cannot complete the tree attempts the child log"
    );
    // A child log is only needed where the tree is actually assembled, and
    // there an unreadable child fails closed (§3.2.2).
    assert!(observer.tree(root).is_err());
    for directory in [&child_dir, &grandchild_dir] {
        fs::set_permissions(
            directory.join("events.jsonl"),
            fs::Permissions::from_mode(0o600),
        )
        .expect("readable child log");
    }
    let tree = observer.tree(root).expect("tree after a lazy load");
    assert_eq!(
        observer.log_open_count(grandchild),
        1,
        "the first completed fold reads each child exactly once"
    );
    assert_eq!(tree.session.session_id, root);
    assert_eq!(tree.children.len(), 1);
    assert_eq!(tree.children[0].session.session_id, child);
    assert_eq!(tree.children[0].children[0].session.session_id, grandchild);
}

/// §8.2 #5: opening a root reads each child log exactly once, leaves the
/// children evicted, and never re-reads them for later queries.
#[cfg(unix)]
#[test]
fn tree_load_reads_each_child_once_and_leaves_them_evicted() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let first = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let second = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    assert!(
        !store.is_tree_loaded(root),
        "a cold store has no loaded trees"
    );
    for child in [first, second] {
        assert_eq!(store.log_open_count(child), 0, "opening reads no child");
    }
    store.get(root).expect("open the root");
    assert!(store.is_tree_loaded(root), "opening a root loads its tree");
    for child in [first, second] {
        // (b) exactly one fold per child, counted at the log itself.
        assert_eq!(store.log_open_count(child), 1, "one fold of {child}");
        assert!(!store.is_resident(child), "children stay out of residency");
        assert!(store.session_exists(child));
    }
    assert_eq!(store.children(root).expect("children").len(), 2);

    // Child logs go unreadable: everything the tree offers is already
    // cached, so further queries keep working and no second load happens.
    for child in [first, second] {
        fs::set_permissions(
            store.session_dir(child).join("events.jsonl"),
            fs::Permissions::from_mode(0o000),
        )
        .expect("unreadable child log");
    }
    assert_eq!(store.children(root).expect("children").len(), 2);
    assert_eq!(store.tree(root).expect("cached tree").children.len(), 2);
    assert_eq!(store.get(root).expect("root again").meta.session_id, root);
    assert_eq!(store.tree(root).expect("tree again").children.len(), 2);
    // (c) further uses of the loaded tree open no child log at all: were the
    // logs still readable this would be indistinguishable from a re-read.
    for child in [first, second] {
        assert_eq!(
            store.log_open_count(child),
            1,
            "the pass runs once for {child}"
        );
    }
}

/// §8.2 #6: addressing a child directly locates it by directory, loads its
/// root's tree first, then serves the child.
#[test]
fn direct_address_child_loads_its_tree_first() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    // Force placement discovery instead of serving from the summary cache.
    let index = store
        .session_dir(root)
        .join(SUBAGENTS_DIR)
        .join(SUBAGENT_INDEX_FILE);
    fs::remove_file(&index).expect("remove child index");
    assert!(!store.is_tree_loaded(root));

    let projection = store.get(child).expect("direct child access");
    assert_eq!(projection.meta.session_id, child);
    assert!(
        store.is_tree_loaded(root),
        "the child's tree completed first"
    );
    assert_eq!(
        store.log_open_count(child),
        2,
        "one bulk fold, plus the read that serves the requested child itself"
    );
    assert!(!store.is_resident(child));
    assert!(index.is_file(), "the load rebuilt the child summary cache");
}

/// Review F2: `summary` and `fork` are the two paths that can answer a child
/// from memory alone — a cached/seeded summary, or a placement copy — and
/// both of those answers are exactly what a bulk pass also produces. Neither
/// may be served, nor a fork filed, before the tree is complete.
#[test]
fn cached_summary_and_fork_do_not_bypass_the_tree_load() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let mut seeded = owner.summary(child).expect("child summary");
    // Content the durable index can carry and a fold cannot invent.
    seeded.meta.title = Some(SessionTitle::new("seeded by the durable index").expect("test title"));
    drop(owner);

    fs::write(
        root_dir(&data, root)
            .join(SUBAGENTS_DIR)
            .join(SUBAGENT_INDEX_FILE),
        serde_json::to_vec(&SubagentIndex {
            version: SUBAGENT_INDEX_VERSION,
            children: vec![IndexedChild {
                summary: seeded,
                terminal_runs: BTreeMap::new(),
            }],
        })
        .expect("encode index"),
    )
    .expect("forge the index");

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    assert!(
        !store.is_tree_loaded(root),
        "a cold store has completed nothing"
    );
    let served = store.summary(child).expect("child summary");
    assert_ne!(
        served.meta.title.as_ref().map(SessionTitle::as_str),
        Some("seeded by the durable index"),
        "the seeded summary is pre-load data and must not be what a load produced"
    );
    assert!(
        store.is_tree_loaded(root),
        "finishing the tree came before the memory-only answer"
    );
    assert_eq!(
        store.log_open_count(child),
        1,
        "and it cost the one read+fold §3.3 allows, not a second read"
    );

    // Same shape from a second cold store: forking a directly-addressed child
    // must not file it into a tree that was never flattened.
    let verifier = SessionStore::open(&data, &cwd).expect("verifier store");
    assert!(!verifier.is_tree_loaded(root));
    let fork_id = verifier
        .fork(child, test_user_input_seq(&verifier, child), test_origin())
        .expect("fork the child");
    assert!(
        verifier.is_tree_loaded(root),
        "the fork completed its source's tree before taking `mutation`"
    );
    assert!(
        verifier.tree_members(root).contains(&fork_id),
        "and filed the result into that tree"
    );
}

/// Observer recording what each completed load delivered, so a test can see
/// the products the engine would have folded in — and can reject them.
#[derive(Default)]
struct CapturingObserver {
    deliveries: Mutex<Vec<(SessionId, usize)>>,
    reject: AtomicBool,
}

impl TreeLoadObserver for CapturingObserver {
    fn tree_loaded(
        &self,
        products: Arc<TreeLoadProducts>,
    ) -> Result<(), crate::session::TreeLoadRejection> {
        if self.reject.load(Ordering::SeqCst) {
            return Err("the engine stopped".into());
        }
        self.deliveries
            .lock()
            .expect("observer lock")
            .push((products.root, products.grants.len()));
        Ok(())
    }
}

fn test_origin() -> cookie_agent_protocol::EventOrigin {
    cookie_agent_protocol::EventOrigin::new("engine:test").expect("static origin is valid")
}

/// One child's `events.jsonl` open count, for tests that create children in a
/// loop.
fn child_log_opens(store: &SessionStore, child: SessionId) -> usize {
    store.log_open_count(child)
}

/// (d) Concurrent triggers on one root coalesce: one fold per child and one
/// delivery of the products, no matter how many threads asked.
#[test]
fn concurrent_tree_load_triggers_fold_each_child_once() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let children = (0..4)
        .map(|_| persist_test_session_with_origin(&owner, delegated_origin(root, root, 1)))
        .collect::<Vec<_>>();
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let observer = Arc::new(CapturingObserver::default());
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");
    let threads = (0..8)
        .map(|_| {
            let store = Arc::clone(&store);
            thread::spawn(move || store.load_tree(root).expect("load the tree"))
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().expect("loader thread");
    }
    for child in &children {
        assert_eq!(
            child_log_opens(&store, *child),
            1,
            "eight triggers folded {child} exactly once"
        );
    }
    assert_eq!(
        observer.deliveries.lock().expect("observer lock").len(),
        1,
        "one completed load delivers its products once"
    );
}

/// (e) The install check is real: every load pass verifies its fold against the
/// per-child fingerprints it read, and a fold that still agrees is published on
/// the first install — never retried. A verification that spuriously reported
/// staleness (a fingerprint derived from anything the fold itself perturbs)
/// would burn the retry budget here. Review L1.
#[test]
fn tree_load_verifies_its_fold_and_publishes_without_retrying() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let observer = Arc::new(CapturingObserver::default());
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");
    let passes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&passes);
    store.install_tree_load_read_hook_for_test(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });

    store.get(root).expect("the uncontended load publishes");
    assert_eq!(
        passes.load(Ordering::SeqCst),
        1,
        "one read pass: the fold verified clean and was installed"
    );
    assert_eq!(store.log_open_count(child), 1, "the child was folded once");
    assert_eq!(
        observer.deliveries.lock().expect("observer lock").len(),
        1,
        "one delivery, in the completion path the install owns"
    );
}

/// Observer that keeps whole product sets, so a test can assert on *what* a
/// fold published instead of only on how many times the pass ran.
#[derive(Default)]
struct ProductsObserver {
    deliveries: Mutex<Vec<Arc<TreeLoadProducts>>>,
}

impl TreeLoadObserver for ProductsObserver {
    fn tree_loaded(
        &self,
        products: Arc<TreeLoadProducts>,
    ) -> Result<(), crate::session::TreeLoadRejection> {
        self.deliveries
            .lock()
            .expect("observer lock")
            .push(products);
        Ok(())
    }
}

/// A committed user title: the cheapest append whose effect is visible in the
/// summary a load publishes, and one that a fold-ignored payload would not be.
fn append_title(store: &SessionStore, id: SessionId, title: &str) {
    store
        .append(
            id,
            None,
            test_origin(),
            EventPayload::SessionTitleCommitted {
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new(title).expect("test title"),
                    client_rename_id: cookie_agent_protocol::ClientRenameId::new(format!(
                        "rename-{}",
                        SessionId::new_v7()
                    ))
                    .expect("test rename id"),
                },
                input_through_seq: 1,
            },
        )
        .expect("commit the title");
}

/// (e′) Review L1, gate F1: the per-child fingerprints are load-bearing, not
/// decorative. A real append through the store's own write path, landing in
/// the window between the read phase and the install, makes that fold stale.
/// The pass re-reads, publishes the fresh fold, and the stale one never
/// marks the tree loaded.
#[test]
fn stale_child_append_causes_refold() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let observer = Arc::new(ProductsObserver::default());
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");

    let passes = Arc::new(AtomicUsize::new(0));
    // What the load state looked like when the re-fold began.
    let loaded_at_refold = Arc::new(AtomicBool::new(true));
    let driver = Arc::downgrade(&store);
    let counted = Arc::clone(&passes);
    let recorded = Arc::clone(&loaded_at_refold);
    store.install_tree_load_read_hook_for_test(move |root| {
        let Some(store) = driver.upgrade() else {
            return;
        };
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            // Move the log this fold already fingerprinted, for real.
            store.open_for_write(child).expect("adopt the child");
            append_title(&store, child, "appended during the read phase");
        } else {
            recorded.store(store.is_tree_loaded(root), Ordering::SeqCst);
        }
    });

    store.get(root).expect("the retried load publishes");
    assert_eq!(
        passes.load(Ordering::SeqCst),
        2,
        "one stale fold, then the re-fold that installed"
    );
    assert!(
        !loaded_at_refold.load(Ordering::SeqCst),
        "`loaded` was never published from the fold that lost the race"
    );
    assert!(store.is_tree_loaded(root), "the fresh fold completed");
    let deliveries = observer.deliveries.lock().expect("observer lock").clone();
    assert_eq!(deliveries.len(), 1, "one publish, from the fresh fold");
    let published = deliveries[0]
        .summaries
        .iter()
        .find(|summary| summary.meta.session_id == child)
        .expect("the child was published");
    assert_eq!(
        published.meta.title.as_ref().map(SessionTitle::as_str),
        Some("appended during the read phase"),
        "the published state contains the event the stale fold missed"
    );
    assert_eq!(
        child_log_opens(&store, child),
        1,
        "the retry folded the child's resident projection, not a second read of its log"
    );
}

/// (e″) Review L1, gate F1: when every unlocked fold loses the race the pass
/// falls back to folding with `mutation` held, and a fold that is still
/// unprovable there is *reported*, never published: nothing is installed,
/// nothing is delivered, and the root stays retryable.
///
/// How this is forced, honestly: the writer is the test hook, which appends
/// from the load's own thread and so re-enters `mutation`. That is the only
/// deterministic way to move a log under that lock — an in-process writer on
/// another thread blocks on it, so in production the condition this branch
/// guards against is a writer outside the process. The test therefore pins
/// the fallback's fail-closed behaviour, not a claim about which writer
/// caused it.
#[test]
fn a_fold_that_always_loses_the_race_reports_the_tree_contended() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let observer = Arc::new(ProductsObserver::default());
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");

    let passes = Arc::new(AtomicUsize::new(0));
    let driver = Arc::downgrade(&store);
    let counted = Arc::clone(&passes);
    store.install_tree_load_read_hook_for_test(move |_| {
        let Some(store) = driver.upgrade() else {
            return;
        };
        if !store.is_owned(child) {
            store.open_for_write(child).expect("adopt the child");
        }
        // Append after every read phase, so no fold's fingerprints survive
        // to its install — including the one taken with `mutation` held.
        append_title(
            &store,
            child,
            &format!("racing append {}", SessionId::new_v7()),
        );
        counted.fetch_add(1, Ordering::SeqCst);
    });

    let error = store
        .load_tree(root)
        .expect_err("a fold that cannot be proven must not publish");
    assert!(
        matches!(error, SessionError::TreeContended(contended) if contended == root),
        "the budget-exhausted pass reports the tree, got {error:?}"
    );
    assert_eq!(
        passes.load(Ordering::SeqCst),
        TREE_LOAD_RACES + 1,
        "every unlocked fold was retried, then one pass with `mutation` held"
    );
    assert!(
        !store.is_tree_loaded(root),
        "an unprovable fold installs nothing, and never marks the tree loaded"
    );
    assert_eq!(
        store.tree_load_status(root),
        TreeLoadStatus::Unloaded,
        "the root stays joinable and retryable after the failure"
    );
    assert!(
        observer
            .deliveries
            .lock()
            .expect("observer lock")
            .is_empty(),
        "no products were delivered from an unproven fold"
    );
}

/// Review L2 + L3: an observer rejection leaves the tree retryable with its
/// products still queued, so the next trigger applies them without a second
/// fold, and each product set is claimed exactly once.
#[test]
fn rejected_tree_load_stays_retryable_and_redelivers_its_products() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let observer = Arc::new(CapturingObserver::default());
    observer.reject.store(true, Ordering::SeqCst);
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");
    assert!(
        matches!(store.load_tree(root), Err(SessionError::TreeRejected(_))),
        "a rejected load fails the access that triggered it"
    );
    assert!(
        !store.is_tree_loaded(root),
        "a rejected load never marks the tree loaded"
    );
    assert_eq!(store.tree_load_status(root), TreeLoadStatus::Pending);

    observer.reject.store(false, Ordering::SeqCst);
    store.load_tree(root).expect("the retry delivers");
    assert!(store.is_tree_loaded(root));
    assert_eq!(child_log_opens(&store, child), 1, "no second fold");
    assert_eq!(
        observer.deliveries.lock().expect("observer lock").len(),
        1,
        "the queued products were claimed exactly once"
    );
}

/// Review L3 / D5: a load that finished before the engine installed its hook
/// is not lost — installing the observer delivers everything queued.
#[test]
fn loads_completed_without_an_observer_are_delivered_when_it_arrives() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    store
        .load_tree(root)
        .expect("a load can complete with no observer installed");
    assert!(store.is_tree_loaded(root), "the store-side pass completed");
    let observer = Arc::new(CapturingObserver::default());
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");
    assert_eq!(
        observer.deliveries.lock().expect("observer lock").clone(),
        vec![(root, 0)],
        "the queued products reached the late observer once"
    );
    assert_eq!(
        child_log_opens(&store, child),
        1,
        "and were never re-folded"
    );
}

/// Review F5: `Loaded` may not be observable while a load's products are
/// still unapplied. A pass that completed with no hook installed leaves them
/// *owed*, so an access on that tree is refused until the hook that arrives
/// later has taken them — and it takes them from the queued fold, never from
/// a second one.
#[test]
fn a_loaded_tree_owes_its_products_until_the_hook_has_taken_them() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    store
        .load_tree(root)
        .expect("a store-side pass completes with no hook installed");
    assert!(
        store.is_tree_loaded(root),
        "the durable install is in place"
    );
    assert!(
        store
            .pending_loads
            .lock()
            .expect("pending load lock")
            .queued
            .contains_key(&root),
        "and its products were never applied"
    );

    // The hook arrives and refuses what it was handed: the tree is loaded,
    // the products are not applied.
    let observer = Arc::new(CapturingObserver::default());
    observer.reject.store(true, Ordering::SeqCst);
    assert!(
        matches!(
            store.set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>),
            Err(SessionError::TreeRejected(_))
        ),
        "a refused delivery fails the install that triggered it"
    );
    assert_eq!(store.tree_load_status(root), TreeLoadStatus::Loaded);
    assert!(
        observer
            .deliveries
            .lock()
            .expect("observer lock")
            .is_empty(),
        "nothing has been applied yet"
    );

    // Serving this tree would answer from state the engine never received.
    assert!(
        matches!(store.get(root), Err(SessionError::TreeRejected(_)),),
        "an access on a loaded-but-unapplied tree fails closed"
    );
    assert!(
        observer
            .deliveries
            .lock()
            .expect("observer lock")
            .is_empty(),
        "the refused delivery applied nothing"
    );

    observer.reject.store(false, Ordering::SeqCst);
    let projection = store
        .get(root)
        .expect("the owed products are delivered, then served");
    assert_eq!(projection.meta.session_id, root);
    assert_eq!(
        observer.deliveries.lock().expect("observer lock").len(),
        1,
        "the queued products reached the hook exactly once"
    );
    assert!(
        !store
            .pending_loads
            .lock()
            .expect("pending load lock")
            .queued
            .contains_key(&root),
        "and nothing is owed any more"
    );
    assert_eq!(
        child_log_opens(&store, child),
        1,
        "delivering them never re-folded the child (§3.3)"
    );
}

/// Observer that answers `parent_run_facts` the way the delegation registry
/// does — from inside a load's delivery — and records what that cost.
struct FactsAtDelivery {
    store: std::sync::Weak<SessionStore>,
    parent: SessionId,
    /// `(child log opens so far, facts resolved)` at delivery time.
    seen: Mutex<Vec<(usize, bool)>>,
}

impl TreeLoadObserver for FactsAtDelivery {
    fn tree_loaded(
        &self,
        _products: Arc<TreeLoadProducts>,
    ) -> Result<(), crate::session::TreeLoadRejection> {
        let store = self
            .store
            .upgrade()
            .expect("the store outlives its own observer");
        let resolved = store
            .parent_run_facts(self.parent)
            .expect("registry lookup")
            .is_some();
        self.seen
            .lock()
            .expect("delivery probe lock")
            .push((store.log_open_count(self.parent), resolved));
        Ok(())
    }
}

/// §4.1.3, review F3: a delegation-parent's facts can never be paid for with
/// a cold child log read. Only that tree's bulk pass folds child logs, and it
/// carries the facts with it — including into the delivery where the registry
/// is rebuilt, which is where a second, differently-timed fold used to happen.
#[test]
fn parent_facts_of_an_unloaded_child_never_open_its_log() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    // `child` is itself a delegation parent: the registry asks it for facts.
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let grandchild = persist_test_session_with_origin(&owner, delegated_origin(root, child, 2));
    drop(owner);

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    assert_eq!(store.log_open_count(child), 0, "a cold store read nothing");
    assert!(
        store.parent_run_facts(child).expect("resolvable").is_none(),
        "facts for an unloaded tree are reported as not knowable yet"
    );
    assert_eq!(
        store.log_open_count(child),
        0,
        "and answering that way opened no child log (§3.3)"
    );

    let observer = Arc::new(FactsAtDelivery {
        store: Arc::downgrade(&store),
        parent: child,
        seen: Mutex::new(Vec::new()),
    });
    store
        .set_tree_load_observer(Arc::clone(&observer) as Arc<dyn TreeLoadObserver>)
        .expect("install observer");
    store.load_tree(root).expect("the tree load runs");

    let seen = observer.seen.lock().expect("delivery probe lock").clone();
    assert_eq!(
        seen,
        vec![(1, true)],
        "delivery resolved the facts from the fold it already made"
    );
    for descendant in [child, grandchild] {
        assert_eq!(
            store.log_open_count(descendant),
            1,
            "{descendant} was folded exactly once by the bulk pass (§3.3)"
        );
    }
    assert!(
        store
            .parent_run_facts(child)
            .expect("facts after the load")
            .is_some(),
        "and they stay resolvable afterwards"
    );
    assert_eq!(
        store.log_open_count(child),
        1,
        "resolving them opened nothing"
    );
    // The root is the one parent the pass cannot know about: its own log is
    // still the answer, and that read is legal.
    assert!(
        store.parent_run_facts(root).expect("root facts").is_some(),
        "a root's facts still fall back to the root's log"
    );
}

/// Review L9: a hostile `subagents/index.json` is dropped, not trusted — the
/// duplicate, a child with no directory, and another root filed as a child
/// none of them become live, and none of them move a real root's placement.
#[test]
fn subagent_index_entries_are_validated_before_they_are_trusted() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let other_root = persist_test_session(&owner);
    let child_summary = owner.summary(child).expect("child summary");
    let other_summary = owner.summary(other_root).expect("other root summary");
    drop(owner);

    let phantom = SessionId::new_v7();
    let entry = |summary: SessionSummary| IndexedChild {
        summary,
        terminal_runs: BTreeMap::new(),
    };
    let forged = SubagentIndex {
        version: SUBAGENT_INDEX_VERSION,
        children: vec![
            entry(child_summary.clone()),
            entry(child_summary.clone()),
            entry(SessionSummary {
                meta: cookie_agent_protocol::SessionMeta {
                    session_id: phantom,
                    ..child_summary.meta.clone()
                },
                usage: None,
                usage_rollup: Default::default(),
            }),
            entry(other_summary),
        ],
    };
    let index_path = root_dir(&data, root)
        .join(SUBAGENTS_DIR)
        .join(SUBAGENT_INDEX_FILE);
    fs::write(
        &index_path,
        serde_json::to_vec(&forged).expect("encode forged index"),
    )
    .expect("forge the index");

    let store = SessionStore::open(&data, &cwd).expect("cold store");
    assert_eq!(
        store
            .children(root)
            .expect("children")
            .into_iter()
            .map(|listed| listed.session_id)
            .collect::<Vec<_>>(),
        vec![child],
        "duplicates, phantoms and foreign roots are ignored"
    );
    assert!(
        !store.session_exists(phantom),
        "an index cannot make a nonexistent session live"
    );
    assert_eq!(
        store.root_of(other_root).expect("placement"),
        other_root,
        "an index entry cannot re-home a real root under another tree"
    );
    assert_eq!(store.root_of(child).expect("placement"), root);
}

/// A session paged out leaves none of its gates or queue reports behind,
/// and one that is held keeps its gate.
#[test]
fn a_session_paged_out_leaves_no_gates_behind() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let held = super::keyed_gate(&store.reopen_gates, root);
    store.queue_now(child);
    assert!(store.publish_locks.lock().unwrap().contains_key(&child));
    assert!(store.reported_queues.lock().unwrap().contains_key(&child));
    assert!(store.evict(child).expect("evict child"));
    assert!(store.evict(root).expect("evict root"));
    assert!(!store.publish_locks.lock().unwrap().contains_key(&child));
    assert!(!store.reported_queues.lock().unwrap().contains_key(&child));
    assert!(store.reopen_gates.lock().unwrap().contains_key(&root));
    drop(held);
    store.get(child).expect("reopen child");
    assert!(store.evict(child).expect("evict child again"));
    assert!(!store.reopen_gates.lock().unwrap().contains_key(&child));
}

/// Review L10: the durable index names a child only once that child's
/// directory is published, so a crash before the publish leaves no entry
/// pointing at a directory that does not exist.
#[test]
fn the_durable_index_names_only_published_children() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("store");
    let root = persist_test_session(&store);
    let child = create_buffered_child(&store, root);
    let index_path = store
        .session_dir(root)
        .join(SUBAGENTS_DIR)
        .join(SUBAGENT_INDEX_FILE);
    let child_dir = root_dir(&data, root)
        .join(SUBAGENTS_DIR)
        .join(child.to_string());
    assert!(!child_dir.exists(), "a buffered child has no directory");

    let indexed = |store: &SessionStore| {
        store
            .read_subagent_index(root)
            .map(|index| {
                index
                    .children
                    .into_iter()
                    .map(|entry| entry.summary.meta.session_id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    assert_eq!(
        indexed(&store),
        Vec::new(),
        "an unpublished child is not named by the durable index"
    );
    // A tree load in that window must not smuggle it into the cache either.
    store.children(root).expect("listing the root tree");
    assert_eq!(
        indexed(&store),
        Vec::new(),
        "the load's cache rewrite skips children with no directory"
    );

    store
        .persist_buffered_session(child)
        .expect("publish the child");
    assert!(child_dir.is_dir(), "the child directory is published");
    assert_eq!(
        indexed(&store),
        vec![child],
        "the published child lands in the durable index"
    );
    assert!(index_path.is_file());
}

/// The record that publishes a child names it in the tree's index once,
/// with the summary that record left.
#[test]
fn a_child_published_by_its_first_record_writes_the_tree_index_once() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let root = persist_test_session(&store);
    let writes = || {
        store
            .index_writes
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = writes();
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    assert_eq!(writes() - before, 1);
    let index = store.read_subagent_index(root).expect("index");
    let entry = index
        .children
        .iter()
        .find(|entry| entry.summary.meta.session_id == child)
        .expect("the published child is named");
    assert_eq!(
        entry.summary.meta.last_event_seq,
        store.get(child).expect("child").meta.last_event_seq
    );
}

/// Ends the session's first run.
fn finish_test_run(store: &SessionStore, id: SessionId) {
    let run = store
        .get(id)
        .expect("session")
        .log
        .events()
        .into_iter()
        .find_map(|event| event.run_id);
    store
        .append(
            id,
            run,
            test_origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
        .expect("finish the run");
}

/// The tree's index is written when a child changes: as it is published and as
/// its run ends, and as it leaves memory only when it changed since. A load that
/// finds the file as it would write it leaves it alone.
#[test]
fn the_tree_index_is_written_only_when_a_child_changed() {
    let temporary = private_tempdir();
    let store = SessionStore::open(temporary.path(), temporary.path()).expect("store");
    let root = persist_test_session(&store);
    let writes = |store: &SessionStore| {
        store
            .index_writes
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = writes(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    finish_test_run(&store, child);
    assert_eq!(writes(&store) - before, 2);
    assert!(store.evict(child).expect("evict"));
    assert_eq!(writes(&store) - before, 2, "nothing changed since its end");

    store
        .append(
            child,
            None,
            test_origin(),
            EventPayload::UserInputQueueVoided {},
        )
        .expect("a record after the run");
    assert!(store.evict(child).expect("evict"));
    assert_eq!(writes(&store) - before, 3);
    let index = store.read_subagent_index(root).expect("index");
    assert_eq!(
        index.children[0].summary.meta,
        cookie_agent_protocol::SessionMeta {
            attachments: Vec::new(),
            last_incoming_message: None,
            settings: Default::default(),
            ..store.meta(child).expect("child")
        }
    );
    drop(store);

    let store = SessionStore::open(temporary.path(), temporary.path()).expect("reopen");
    store.load_tree(root).expect("load");
    assert_eq!(writes(&store), 0, "the file is what the load would write");
}

/// Nothing syncs the tree's index, so a power loss can leave an older one, an
/// empty one, or none: the next load answers from the children and rewrites it.
#[test]
fn a_tree_index_a_crash_left_behind_is_not_trusted() {
    let temporary = private_tempdir();
    let store = SessionStore::open(temporary.path(), temporary.path()).expect("store");
    let root = persist_test_session(&store);
    let first = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let path = store.subagent_index_path(root);
    let older = fs::read(&path).expect("index of the first child, running");
    finish_test_run(&store, first);
    let second = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    finish_test_run(&store, second);
    let expected = store.children(root).expect("children");
    let latest = fs::read(&path).expect("index of both, ended");
    drop(store);

    for left in [Some(older), Some(Vec::new()), None] {
        match &left {
            Some(bytes) => fs::write(&path, bytes).expect("leave an older index"),
            None => fs::remove_file(&path).expect("leave no index"),
        }
        let store = SessionStore::open(temporary.path(), temporary.path()).expect("reopen");
        assert_eq!(store.children(root).expect("children"), expected);
        for child in [first, second] {
            assert_eq!(
                store.summary(child).expect("summary").meta.status,
                SessionStatus::Completed
            );
        }
        assert_eq!(fs::read(&path).expect("rewritten index"), latest);
    }
}

/// Reading a tree another process holds answers from the children too, but leaves
/// that process its index.
#[test]
fn a_tree_index_is_left_to_the_process_that_holds_the_tree() {
    let temporary = private_tempdir();
    let store = SessionStore::open(temporary.path(), temporary.path()).expect("store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let path = store.subagent_index_path(root);
    let older = fs::read(&path).expect("index of the child, running");
    finish_test_run(&store, child);
    let expected = store.children(root).expect("children");
    let root_dir = store.tree_root_dir(root);
    drop(store);
    fs::write(&path, &older).expect("an index the holder has yet to write");

    let holder = crate::ownership::try_acquire(&root_dir).expect("hold the tree");
    let store = SessionStore::open(temporary.path(), temporary.path()).expect("reopen");
    assert_eq!(store.children(root).expect("children"), expected);
    assert_eq!(fs::read(&path).expect("index"), older);
    drop((store, holder));

    let store = SessionStore::open(temporary.path(), temporary.path()).expect("reopen");
    assert_eq!(store.children(root).expect("children"), expected);
    assert_ne!(fs::read(&path).expect("index"), older);
}

/// Creates a delegated child that stays buffered (published nowhere).
fn create_buffered_child(store: &SessionStore, root: SessionId) -> SessionId {
    let session_id = SessionId::new_v7();
    store
        .create(
            session_id,
            test_origin(),
            EventPayload::SessionCreated {
                delegation_ceiling: None,
                inherited_models: Vec::new(),
                cron: None,
                webhook: None,
                history_format: cookie_agent_protocol::HISTORY_FORMAT,
                short_id: "test_00000000".into(),
                origin: delegated_origin(root, root, 1),
                cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test")
                    .expect("static identity is valid"),
                creation_selection: crate::test_support::run_selection("test"),
                creation_agent: Some(Box::new(crate::test_support::agent_snapshot(
                    "test",
                    AgentMode::Primary,
                ))),
                revisions: cookie_agent_protocol::RuntimeRevisions {
                    runtime_revision: RuntimeRevision::new(format!("sha256:{}", "1".repeat(64)))
                        .expect("static revision is valid"),
                    catalog_revision: CatalogRevision::new(format!("sha256:{}", "2".repeat(64)))
                        .expect("static revision is valid"),
                    provider_state_revision: ProviderStateRevision::new(format!(
                        "sha256:{}",
                        "3".repeat(64)
                    ))
                    .expect("static revision is valid"),
                    model_revision: ModelRevision::new(format!("sha256:{}", "4".repeat(64)))
                        .expect("static revision is valid"),
                    agent_revision: AgentRevision::new(format!("sha256:{}", "5".repeat(64)))
                        .expect("static revision is valid"),
                    recipe_registry_revision: RecipeRegistryRevision::new(format!(
                        "sha256:{}",
                        "6".repeat(64)
                    ))
                    .expect("static revision is valid"),
                    manifest_revision: cookie_agent_protocol::ModelSnapshotRevision::new(format!(
                        "sha256:{}",
                        "7".repeat(64)
                    ))
                    .expect("static revision is valid"),
                },
            },
        )
        .expect("create a buffered child");
    session_id
}

/// Review L11 / D6: publishing merges onto a directory that is *exactly* the
/// `subagents` scaffold. Anything else — an empty directory, or a name the
/// prepared files would have to overwrite — fails closed instead of replacing
/// bytes another writer owns.
#[test]
fn publishing_refuses_a_destination_that_is_not_the_scaffold() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("store");
    let session_id = create_buffered_test_session(&store);
    let final_dir = store.session_dir(session_id);

    // An empty directory is not a scaffold: `.all()` on an empty listing must
    // not be read as "only the scaffold lives here".
    fs::create_dir_all(&final_dir).expect("pre-create the destination");
    assert!(
        matches!(
            store.persist_buffered_session(session_id),
            Err(SessionError::SessionLocked(id)) if id == session_id
        ),
        "an empty directory is not a scaffold"
    );
    fs::remove_dir_all(&final_dir).expect("clear the destination");

    // A foreign file beside the scaffold means somebody else owns it, and the
    // prepared `events.jsonl` must not be renamed over it.
    fs::create_dir_all(final_dir.join(SUBAGENTS_DIR)).expect("scaffold");
    write_private_test_file(&final_dir.join(EVENTS_FILE), "someone else's log");
    assert!(
        matches!(
            store.persist_buffered_session(session_id),
            Err(SessionError::SessionLocked(id)) if id == session_id
        ),
        "a destination collision is rejected, never renamed over"
    );
    assert_eq!(
        fs::read_to_string(final_dir.join(EVENTS_FILE)).expect("foreign log"),
        "someone else's log",
        "the rejected publish left the foreign bytes alone"
    );
}

/// D6, the case the scaffold exists for: a root whose child was filed while
/// the root was still buffered merges its prepared files into that scaffold.
#[test]
fn publishing_merges_onto_a_bare_subagents_scaffold() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("store");
    let root = create_buffered_test_session(&store);
    // Filing a child under an unpublished root brings the scaffold into being.
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let root_dir = store.session_dir(root);
    assert!(
        root_dir.join(SUBAGENTS_DIR).is_dir(),
        "the child created the root scaffold"
    );
    assert!(
        !root_dir.join(EVENTS_FILE).is_file(),
        "the root itself is not published yet"
    );

    store.persist_buffered_session(root).expect("publish root");
    assert!(
        root_dir.join(EVENTS_FILE).is_file(),
        "the merged log is durable"
    );
    assert!(
        root_dir.join(SESSION_META_FILE).is_file(),
        "the merged metadata cache is durable"
    );
    assert!(
        root_dir
            .join(SUBAGENTS_DIR)
            .join(child.to_string())
            .is_dir(),
        "the scaffold child survived the merge"
    );
    assert_eq!(store.children(root).expect("children").len(), 1);
    assert_eq!(store.root_of(child).expect("placement"), root);
}

/// D8 / review L12: seeding from `subagents/index.json` drops the derived
/// per-session `usage` while keeping the durable rollups.
#[test]
fn forged_index_usage_is_never_served() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let mut summary = owner.summary(child).expect("child summary");
    summary.usage = Some(Usage {
        input_tokens: Some(4_321),
        ..Default::default()
    });
    summary.usage_rollup.input_tokens = 99;
    drop(owner);

    fs::write(
        root_dir(&data, root)
            .join(SUBAGENTS_DIR)
            .join(SUBAGENT_INDEX_FILE),
        serde_json::to_vec(&SubagentIndex {
            version: SUBAGENT_INDEX_VERSION,
            children: vec![IndexedChild {
                summary,
                terminal_runs: BTreeMap::new(),
            }],
        })
        .expect("encode index"),
    )
    .expect("forge the index");

    // Nothing reads `index.json` when a store opens, and a summary of a cold
    // child completes its tree first, so the answer comes from the child's own
    // log rather than from a cache someone could have forged (tree-local B1).
    let store = SessionStore::open(&data, &cwd).expect("cold store");
    let seeded = store.summary(child).expect("child summary");
    assert!(seeded.usage.is_none(), "the child log reported no usage");
    assert_eq!(
        seeded.usage_rollup.input_tokens, 0,
        "the forged rollup is not served"
    );
    assert_eq!(
        store
            .children(root)
            .expect("children")
            .into_iter()
            .next()
            .expect("listed child")
            .usage,
        None,
        "and neither does the listing"
    );
}

/// §8.2 #11: a fork inherits the source's tree, so fork-of-root is published
/// into its month and fork-of-child into the same root's `subagents/`.
#[test]
fn fork_placement_follows_the_source_tree() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("session store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let origin = cookie_agent_protocol::EventOrigin::new("client:test").unwrap();

    let root_fork = store
        .fork(root, test_user_input_seq(&store, root), origin.clone())
        .expect("fork of root");
    let child_fork = store
        .fork(child, test_user_input_seq(&store, child), origin)
        .expect("fork of child");

    let root_dir = store.session_dir(root);
    assert_eq!(
        store.session_dir(root_fork),
        super::root_dir_in(&store.sessions_dir, root_fork)
    );
    assert_eq!(
        store.session_dir(child_fork).parent(),
        Some(root_dir.join(SUBAGENTS_DIR).as_path())
    );
    assert!(matches!(
        store
            .get(child_fork)
            .expect("forked child")
            .meta
            .origin,
        SessionOrigin::Delegated {
            root_session_id,
            parent_session_id,
            ..
        } if root_session_id == root && parent_session_id == root
    ));
    let index = store.tree_members(root);
    assert!(index.contains(&child));
    assert!(index.contains(&child_fork));
    assert!(
        !store
            .children(root)
            .expect("children")
            .into_iter()
            .any(|listed| listed.session_id == root_fork)
    );
    assert!(root_dir.join(SUBAGENTS_DIR).join("index.json").is_file());
}

#[test]
fn settled_recursive_children_does_not_rewrite_the_index() {
    let temporary = private_tempdir();
    let store = SessionStore::open(temporary.path(), temporary.path()).expect("store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let grandchild = persist_test_session_with_origin(&store, delegated_origin(root, child, 2));
    let sibling = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let buffered = create_buffered_child(&store, root);
    store.load_tree(root).expect("warm the tree");

    let index_path = store.subagent_index_path(root);
    let mut original = fs::read(&index_path).expect("published index");
    // Even an otherwise identical atomic rewrite would remove the whitespace.
    original.extend_from_slice(b"\n \n");
    fs::write(&index_path, &original).expect("mark the index");

    let mut pending = vec![root];
    let mut visited = HashSet::new();
    while let Some(parent) = pending.pop() {
        assert!(visited.insert(parent));
        pending.extend(
            store
                .children(parent)
                .expect("direct children")
                .into_iter()
                .map(|child| child.session_id),
        );
    }
    assert_eq!(
        visited,
        HashSet::from([root, child, grandchild, sibling, buffered])
    );
    assert_eq!(fs::read(&index_path).expect("settled index"), original);
}

#[test]
fn tree_snapshot_skips_cycles_in_cached_edges() {
    let temporary = private_tempdir();
    let store = SessionStore::open(temporary.path(), temporary.path()).expect("store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let nested = persist_test_session_with_origin(&store, delegated_origin(root, child, 2));
    store.load_tree(root).expect("warm the tree");
    store.record_child_edge(root, nested, child);

    let tree = store
        .tree(root)
        .expect("cyclic edge does not revisit the child");
    assert_eq!(tree.children[0].session.session_id, child);
    assert_eq!(tree.children[0].children[0].session.session_id, nested);
    assert!(tree.children[0].children[0].children.is_empty());
}

#[test]
fn loaded_reader_discovers_foreign_children_and_repairs_missing_entries() {
    let temporary = private_tempdir();
    let owner = SessionStore::open(temporary.path(), temporary.path()).expect("owner");
    let root = persist_test_session(&owner);
    let first = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let index_path = owner.subagent_index_path(root);
    let observer = SessionStore::open(temporary.path(), temporary.path()).expect("observer");
    observer
        .load_tree(root)
        .expect("observer loads the initial tree");

    let second = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let run = owner
        .get(second)
        .unwrap()
        .log
        .events()
        .into_iter()
        .find_map(|event| event.run_id)
        .expect("second child's run");
    owner
        .append(
            second,
            Some(run),
            test_origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
        .expect("publish the terminal status");
    let mut published = fs::read(&index_path).expect("owner's updated index");
    published.push(b'\n');
    fs::write(&index_path, &published).expect("mark the owner's index");
    assert_eq!(
        observer.tree_child_ids(root).unwrap()[&root],
        vec![first, second]
    );
    assert_eq!(
        fs::read(&index_path).unwrap(),
        published,
        "the owner already indexed it"
    );

    // Model a crash after publishing two directories, but before the owner's
    // index refresh. The observer has already completed its own bulk load.
    let third = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let nested = persist_test_session_with_origin(&owner, delegated_origin(root, third, 2));
    // Force the first index replacement to fail. Retrying must not skip the
    // write just because in-memory discovery succeeded and an index exists.
    fs::remove_file(&index_path).expect("clear the index path");
    create_private_test_dir_all(&index_path);
    assert!(observer.tree_child_ids(root).is_err());
    fs::remove_dir(&index_path).expect("unblock index replacement");
    fs::write(&index_path, &published).expect("restore the pre-publication index");
    let members = observer
        .tree_child_ids(root)
        .expect("discover unindexed directories");
    assert_eq!(members[&root], vec![first, second, third]);
    assert_eq!(members[&third], vec![nested]);
    assert_eq!(
        observer.log_open_count(nested),
        0,
        "discovery used the metadata cache"
    );
    let indexed = || {
        let index = observer.read_subagent_index(root).expect("repaired index");
        let second_entry = index
            .children
            .iter()
            .find(|entry| entry.summary.meta.session_id == second)
            .expect("indexed foreign child");
        assert_eq!(
            second_entry.terminal_runs[&run.to_string()],
            SessionStatus::Completed
        );
        index
            .children
            .into_iter()
            .map(|child| child.summary.meta.session_id)
            .collect::<HashSet<_>>()
    };
    assert_eq!(indexed(), HashSet::from([first, second, third, nested]));

    fs::remove_file(&index_path).expect("lose the index after discovery");
    assert_eq!(observer.tree_child_ids(root).unwrap(), members);
    assert_eq!(indexed(), HashSet::from([first, second, third, nested]));
}

/// §8.2 #12: `subagents/index.json` is a cache. Corrupt or missing content
/// never fails a startup, and placement discovery rebuilds it.
#[test]
fn subagent_index_corruption_is_rebuilt_not_fatal() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let index_path = store
        .session_dir(root)
        .join(SUBAGENTS_DIR)
        .join(SUBAGENT_INDEX_FILE);
    assert!(index_path.is_file(), "index written on child creation");
    drop(store);

    for corruption in ["not json at all", "{\"version\": 99, \"children\": []}"] {
        fs::write(&index_path, corruption).expect("corrupt index");
        let observer = SessionStore::open(&data, &cwd).expect("cold open with corrupt index");
        let listed = observer
            .children(root)
            .expect("children")
            .into_iter()
            .map(|child| child.session_id)
            .collect::<Vec<_>>();
        // The directory scan re-adopts the filed child and rebuilds the cache.
        assert!(listed.contains(&child), "placement rescans filed children");
        let rebuilt: serde_json::Value =
            serde_json::from_slice(&fs::read(&index_path).expect("rebuilt index"))
                .expect("valid index json");
        assert_eq!(
            rebuilt["version"],
            serde_json::json!(SUBAGENT_INDEX_VERSION)
        );
        assert_eq!(rebuilt["children"].as_array().expect("children").len(), 1);
        drop(observer);
    }

    fs::remove_file(&index_path).expect("remove index");
    let observer = SessionStore::open(&data, &cwd).expect("cold open with missing index");
    assert!(
        observer
            .children(root)
            .expect("children")
            .into_iter()
            .any(|listed| listed.session_id == child)
    );
}

/// Starts a model attempt in the session's first run.
fn start_test_attempt(store: &SessionStore, session_id: SessionId) -> TestAttempt {
    let projection = store.get(session_id).expect("session projection");
    let (run_id, resolved_model, prompt_fingerprint) = projection
        .log
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::RunStarted { agent, .. } => Some((
                event.run_id.expect("run id"),
                agent
                    .as_deref()
                    .expect("a format-8 snapshot")
                    .selected_suffix()[0]
                    .resolved
                    .clone(),
                agent
                    .as_deref()
                    .expect("a format-8 snapshot")
                    .prompt_fingerprint
                    .clone(),
            )),
            _ => None,
        })
        .expect("run event");
    let attempt_id = AttemptId::new_v7();
    store
        .append(
            session_id,
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model,
                prompt_fingerprint: prompt_fingerprint.clone(),
            },
        )
        .expect("start attempt");
    TestAttempt {
        run_id,
        attempt_id,
        prompt_fingerprint,
    }
}

struct TestAttempt {
    run_id: RunId,
    attempt_id: AttemptId,
    prompt_fingerprint: cookie_agent_protocol::Sha256Digest,
}

/// Appends an in-run record the projection fold ignores, which only moves
/// the metadata tip.
fn append_test_in_run_record(
    store: &SessionStore,
    session_id: SessionId,
    attempt: &TestAttempt,
) -> Arc<cookie_agent_protocol::StoredEvent> {
    store
        .append(
            session_id,
            Some(attempt.run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::ModelRequestPrepared {
                attempt_id: attempt.attempt_id,
                prompt_fingerprint: attempt.prompt_fingerprint.clone(),
            },
        )
        .expect("append in-run record")
}

fn read_test_meta_cache(store: &SessionStore, id: SessionId) -> cookie_agent_protocol::SessionMeta {
    let dir = store.session_dir(id);
    super::read_cache(&meta_path(&dir), &dir.join(EVENTS_FILE)).expect("read metadata cache")
}

/// A session's attachments are part of its listed metadata: attaching and
/// detaching update it, write the `metadata` cache through, and announce
/// the session to every connection.
#[test]
fn attaching_and_detaching_keep_the_metadata_attachments_current() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    assert!(store.get(session_id).unwrap().meta.attachments.is_empty());
    let mut changes = store.subscribe_index_changes();
    let origin = || cookie_agent_protocol::EventOrigin::new("user").unwrap();
    let name = cookie_agent_protocol::AttachmentName::new("labpc_api").unwrap();
    store
        .append(
            session_id,
            None,
            origin(),
            EventPayload::RuntimeAttached {
                name: name.clone(),
                runtime_id: cookie_agent_protocol::RuntimeId::new("labpc").unwrap(),
                capability: cookie_agent_protocol::CapabilityName::coding(),
                kind: cookie_agent_protocol::RuntimeKind::coding(),
                workspace: Some("/srv/api".into()),
            },
        )
        .unwrap();
    let meta = store.get(session_id).unwrap().meta.clone();
    let attached = meta
        .attachments
        .iter()
        .map(|attachment| {
            (
                attachment.name.as_str(),
                attachment.runtime_id.as_str(),
                attachment.capability.as_str(),
                attachment.workspace.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        attached,
        [("labpc_api", "labpc", "coding", Some("/srv/api"))]
    );
    assert_eq!(read_test_meta_cache(&store, session_id), meta);
    let announced = |changes: &mut tokio::sync::broadcast::Receiver<_>| loop {
        match changes.try_recv().expect("an index change") {
            cookie_agent_protocol::SessionsChangedNotification::Upserted { session }
                if session.session_id == session_id =>
            {
                break session.attachments;
            }
            _ => {}
        }
    };
    assert_eq!(announced(&mut changes), meta.attachments);

    store
        .append(
            session_id,
            None,
            origin(),
            EventPayload::RuntimeDetached { name },
        )
        .unwrap();
    let meta = store.get(session_id).unwrap().meta.clone();
    assert!(meta.attachments.is_empty());
    assert_eq!(read_test_meta_cache(&store, session_id), meta);
    assert!(announced(&mut changes).is_empty());

    // A cache an older build wrote has no attachments and still decodes.
    let dir = store.session_dir(session_id);
    let mut older = serde_json::to_value(&meta).unwrap();
    older.as_object_mut().unwrap().remove("attachments");
    fs::write(meta_path(&dir), serde_json::to_vec(&older).unwrap()).unwrap();
    assert_eq!(read_test_meta_cache(&store, session_id), meta);
}

/// The first upserted metadata of `session_id` among `changes` received so
/// far.
fn announced_waiting(
    changes: &mut tokio::sync::broadcast::Receiver<
        cookie_agent_protocol::SessionsChangedNotification,
    >,
    session_id: SessionId,
) -> Vec<WaitingOn> {
    loop {
        match changes.try_recv().expect("an index change") {
            cookie_agent_protocol::SessionsChangedNotification::Upserted { session }
                if session.session_id == session_id =>
            {
                break session.waiting_on;
            }
            _ => {}
        }
    }
}

/// An active goal makes the session wait on it: activating and resuming
/// the goal add it, pausing removes it, and the fold, the `metadata` cache,
/// a rebuild of that cache, and `session.changed` all agree. It is reported
/// while a run is going too; clients show the run.
#[test]
fn an_active_goal_is_what_the_session_waits_on() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let run_id = start_test_attempt(&store, session_id).run_id;
    assert!(store.get(session_id).unwrap().meta.waiting_on.is_empty());
    let mut changes = store.subscribe_index_changes();
    let goal_id = cookie_agent_protocol::GoalId::new_v7();
    let append = |payload| {
        store
            .append(session_id, None, test_origin(), payload)
            .expect("append goal event");
    };
    let lifecycle = |status, revision| EventPayload::GoalLifecycleChanged {
        goal_id,
        status,
        requirements: None,
        reason: None,
        revision,
        selection: None,
    };

    append(EventPayload::GoalActivated {
        goal_id,
        objective: "ship it".into(),
        requirements: vec![],
        introduced: false,
        revision: 1,
        selection: None,
    });
    let meta = store.get(session_id).unwrap().meta.clone();
    assert_eq!(meta.waiting_on, [WaitingOn::Goal]);
    // The run goes on: running and waiting are separate facts.
    assert_eq!(meta.status, SessionStatus::Running);
    assert_eq!(read_test_meta_cache(&store, session_id), meta);
    assert_eq!(
        announced_waiting(&mut changes, session_id),
        [WaitingOn::Goal]
    );

    store
        .append(
            session_id,
            Some(run_id),
            test_origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
        .unwrap();
    let meta = store.get(session_id).unwrap().meta.clone();
    assert_eq!(meta.status, SessionStatus::Completed);
    assert_eq!(meta.waiting_on, [WaitingOn::Goal]);

    // A checklist revision keeps the goal active.
    append(EventPayload::GoalChecklistRevised {
        goal_id,
        requirements: vec![cookie_agent_protocol::GoalItem {
            description: "write it".into(),
            status: cookie_agent_protocol::GoalRequirementStatus::Pending,
        }],
        revision: 2,
    });
    assert_eq!(
        store.get(session_id).unwrap().meta.waiting_on,
        [WaitingOn::Goal]
    );
    // An invalid transition changes nothing: completing needs every item
    // finished.
    append(lifecycle(GoalStatus::Completed, 3));
    assert_eq!(
        store.get(session_id).unwrap().meta.waiting_on,
        [WaitingOn::Goal]
    );

    // A paused goal schedules nothing.
    while changes.try_recv().is_ok() {}
    append(lifecycle(GoalStatus::Paused, 4));
    let meta = store.get(session_id).unwrap().meta.clone();
    assert!(meta.waiting_on.is_empty());
    assert_eq!(read_test_meta_cache(&store, session_id), meta);
    assert!(announced_waiting(&mut changes, session_id).is_empty());

    append(lifecycle(GoalStatus::Active, 5));
    let meta = store.get(session_id).unwrap().meta.clone();
    assert_eq!(meta.waiting_on, [WaitingOn::Goal]);
    assert_eq!(
        announced_waiting(&mut changes, session_id),
        [WaitingOn::Goal]
    );

    // A fresh fold and a rebuilt cache keep it.
    let refolded = projection(store.get(session_id).unwrap().log.clone()).unwrap();
    assert_eq!(refolded.meta.waiting_on, [WaitingOn::Goal]);
    let dir = store.session_dir(session_id);
    fs::write(meta_path(&dir), b"not metadata").unwrap();
    assert_eq!(
        store.read_meta(session_id, &dir).unwrap().waiting_on,
        [WaitingOn::Goal]
    );
    assert_eq!(
        read_test_meta_cache(&store, session_id).waiting_on,
        [WaitingOn::Goal]
    );

    // Cancelling ends the goal for good.
    append(lifecycle(GoalStatus::Cancelled, 6));
    assert!(store.get(session_id).unwrap().meta.waiting_on.is_empty());
    let refolded = projection(store.get(session_id).unwrap().log.clone()).unwrap();
    assert!(refolded.meta.waiting_on.is_empty());
}

/// What the engine's live producers make a session wait on joins the
/// fold's goal wherever metadata leaves the store, is announced only when
/// it changes, and never reaches the projection or the `metadata` cache.
#[test]
fn live_waits_join_the_goal_in_announcements_but_never_the_cache() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    store
        .append(
            session_id,
            None,
            test_origin(),
            EventPayload::GoalActivated {
                goal_id: cookie_agent_protocol::GoalId::new_v7(),
                objective: "ship it".into(),
                requirements: vec![],
                introduced: false,
                revision: 1,
                selection: None,
            },
        )
        .unwrap();
    let mut changes = store.subscribe_index_changes();

    set_live_waiting(
        &store,
        session_id,
        vec![WaitingOn::BackgroundCall, WaitingOn::ExternalProducer],
    );
    assert_eq!(
        announced_waiting(&mut changes, session_id),
        [
            WaitingOn::Goal,
            WaitingOn::BackgroundCall,
            WaitingOn::ExternalProducer
        ]
    );
    let meta = store.get(session_id).unwrap().meta.clone();
    assert_eq!(meta.waiting_on, [WaitingOn::Goal]);
    assert_eq!(read_test_meta_cache(&store, session_id), meta);
    assert_eq!(
        store.for_clients(meta.clone()).waiting_on,
        [
            WaitingOn::Goal,
            WaitingOn::BackgroundCall,
            WaitingOn::ExternalProducer
        ]
    );

    // The same waits again announce nothing.
    set_live_waiting(
        &store,
        session_id,
        vec![WaitingOn::BackgroundCall, WaitingOn::ExternalProducer],
    );
    assert!(changes.try_recv().is_err());

    // An appended event's announcement carries them too.
    store
        .append(
            session_id,
            None,
            test_origin(),
            EventPayload::SessionProjectSet {
                project: Some(cookie_agent_protocol::ProjectId::new("0199a1b2-c3d4").unwrap()),
            },
        )
        .unwrap();
    assert_eq!(
        announced_waiting(&mut changes, session_id),
        [
            WaitingOn::Goal,
            WaitingOn::BackgroundCall,
            WaitingOn::ExternalProducer
        ]
    );

    set_live_waiting(&store, session_id, Vec::new());
    assert_eq!(
        announced_waiting(&mut changes, session_id),
        [WaitingOn::Goal]
    );
    set_live_waiting(&store, session_id, vec![WaitingOn::Subagent]);
    store.forget_live_waiting(&HashSet::from([session_id]));
    assert_eq!(store.for_clients(meta).waiting_on, [WaitingOn::Goal]);
}

/// A concurrent list/tree read is not a notification to other sidebars.
#[test]
fn reading_a_root_does_not_swallow_its_subagent_count_announcement() {
    let temp = private_tempdir();
    let cwd = temp.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temp.path().join("data"), &cwd).unwrap();
    let root = create_buffered_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    let log = store.get(child).unwrap().log.clone();
    let run = log.last_event().unwrap().run_id.unwrap();
    let (syncing, release) = log.install_sync_hook_for_test();
    let mut changes = store.subscribe_index_changes();
    let writer = Arc::clone(&store);
    let finish = thread::spawn(move || {
        writer
            .append(
                child,
                Some(run),
                test_origin(),
                EventPayload::RunFinished {
                    outcome: cookie_agent_protocol::RunOutcome::completed(None).into(),
                },
            )
            .unwrap();
    });
    syncing.recv().unwrap();
    // The projection already changed; its notification waits for disk sync.
    let read = store.for_clients(store.meta(root).unwrap());
    release.send(()).unwrap();
    finish.join().unwrap();
    assert_eq!((read.subagents, read.running_subagents), (1, 0));
    let root_changes: Vec<_> = std::iter::from_fn(|| changes.try_recv().ok())
        .filter_map(|change| match change {
            cookie_agent_protocol::SessionsChangedNotification::Upserted { session }
                if session.session_id == root =>
            {
                Some((session.subagents, session.running_subagents))
            }
            _ => None,
        })
        .collect();
    assert_eq!(root_changes, [(1, 0)]);
}

/// A root counts its subagents in memory and paged out, and those running;
/// its members are listed in the order of their ids' text.
#[test]
fn a_root_counts_its_running_subagents_and_lists_them_in_text_order() {
    let temp = private_tempdir();
    let cwd = temp.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temp.path().join("data"), &cwd).unwrap();
    let root = persist_test_session(&store);
    let ids = [
        "f0000000-0000-7000-8000-000000000000",
        "0a000000-0000-7000-8000-000000000000",
        "a0000000-0000-7000-8000-000000000000",
    ]
    .map(|id| {
        persist_test_session_with_id(&store, id.parse().unwrap(), delegated_origin(root, root, 1))
    });
    for finished in &ids[1..] {
        let run = store
            .get(*finished)
            .unwrap()
            .log
            .last_event()
            .unwrap()
            .run_id;
        store
            .append(
                *finished,
                run,
                test_origin(),
                EventPayload::RunFinished {
                    outcome: cookie_agent_protocol::RunOutcome::completed(None).into(),
                },
            )
            .unwrap();
    }
    assert!(store.evict(ids[2]).unwrap());
    let meta = store.for_clients(store.meta(root).unwrap());
    assert_eq!((meta.subagents, meta.running_subagents), (3, 1));
    let members = store.tree_members(root);
    let mut by_text = members.clone();
    by_text.sort_by_key(ToString::to_string);
    assert_eq!(members, by_text);
}

/// Records `kinds` for `id` and announces it when that changed, as the
/// engine's `refresh_live_waiting` does.
fn set_live_waiting(store: &SessionStore, id: SessionId, kinds: Vec<WaitingOn>) {
    if store.record_live_waiting(id, kinds) {
        store.announce_live_waiting(id);
    }
}

/// In-run records that only move the tip leave the `metadata` cache alone;
/// the run's terminal event changes its status and brings it fully up to
/// date, and outside a run the tip is written through.
#[test]
fn in_run_fold_ignored_records_defer_the_metadata_cache_until_the_run_ends() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let before = read_test_meta_cache(&store, session_id);
    assert_eq!(before, store.get(session_id).unwrap().meta);

    // `ModelAttemptStarted` only moves the tip as well.
    let attempt = start_test_attempt(&store, session_id);
    let mut last = before.last_event_seq;
    for _ in 0..3 {
        last = append_test_in_run_record(&store, session_id, &attempt).seq;
    }
    assert_eq!(
        read_test_meta_cache(&store, session_id),
        before,
        "fold-ignored records inside a run do not rewrite metadata"
    );
    assert!(store.meta_cache_is_deferred(session_id));
    assert_eq!(store.get(session_id).unwrap().meta.last_event_seq, last);

    store
        .append(
            session_id,
            Some(attempt.run_id),
            test_origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
        .unwrap();
    let completed = store.get(session_id).unwrap().meta.clone();
    assert_eq!(read_test_meta_cache(&store, session_id), completed);
    assert!(!store.meta_cache_is_deferred(session_id));

    // No run is in flight any more, so nothing would close a deferral.
    let idle = append_test_in_run_record(&store, session_id, &attempt);
    let cached = read_test_meta_cache(&store, session_id);
    assert_eq!(cached.last_event_seq, idle.seq);
    assert_eq!(cached, store.get(session_id).unwrap().meta);
}

/// A tip deferred by an in-run append is flushed when the session is evicted
/// and when the store releases its trees, so the next reader of `metadata` —
/// another process, or this one after eviction — sees the log's tip.
#[test]
fn deferred_metadata_tip_is_flushed_on_eviction_and_release() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).unwrap();

    let evicted = persist_test_session(&store);
    let attempt = start_test_attempt(&store, evicted);
    append_test_in_run_record(&store, evicted, &attempt);
    let resident = store.get(evicted).unwrap().meta.clone();
    assert_ne!(read_test_meta_cache(&store, evicted), resident);
    assert!(store.evict(evicted).expect("evict"));
    assert_eq!(read_test_meta_cache(&store, evicted), resident);
    assert!(!store.meta_cache_is_deferred(evicted));

    let released = persist_test_session(&store);
    let attempt = start_test_attempt(&store, released);
    append_test_in_run_record(&store, released, &attempt);
    let resident = store.get(released).unwrap().meta.clone();
    let session_dir = store.session_dir(released);
    assert_ne!(read_test_meta_cache(&store, released), resident);
    drop(store);
    assert_eq!(
        super::read_cache(&meta_path(&session_dir), &session_dir.join(EVENTS_FILE))
            .expect("metadata after release"),
        resident
    );
}

/// A fork assembled in memory and written whole reads back from disk as
/// exactly the log and projection it went resident with.
#[test]
fn a_fork_reads_back_as_the_log_it_went_resident_with() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let source = persist_test_session(&store);
    let attempt = start_test_attempt(&store, source);
    let through = append_test_in_run_record(&store, source, &attempt).seq;
    append_test_in_run_record(&store, source, &attempt);

    let fork = store.fork(source, through, test_origin()).expect("fork");
    let resident = store.get(fork).expect("resident fork");
    let events = resident.log.event_snapshot();
    assert_eq!(
        events.len() as u64,
        through + 2,
        "the prefix, the interrupted open run and the fork title"
    );
    assert!(matches!(
        events[through as usize].payload,
        EventPayload::RunFinished {
            outcome: cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::RunOutcome::Interrupted { .. }
            )
        }
    ));
    assert!(matches!(
        events[through as usize + 1].payload,
        EventPayload::SessionTitleCommitted { .. }
    ));
    assert!(events.iter().all(|event| event.session_id == fork));

    let on_disk =
        crate::events::EventLog::open_read_only(store.session_dir(fork).join(EVENTS_FILE), fork)
            .expect("fork log reads back");
    assert_eq!(on_disk.events(), resident.log.events());
    let reference = super::projection_fold(resident.log.clone()).expect("reference fold");
    super::assert_projection_equivalent(&resident, &reference);
    assert_eq!(read_test_meta_cache(&store, fork), resident.meta);
    assert_eq!(
        resident.meta.status,
        cookie_agent_protocol::SessionStatus::Interrupted
    );

    // The fork appends to the file it was published as.
    let next = append_test_title(&store, fork);
    let reread =
        crate::events::EventLog::open_read_only(store.session_dir(fork).join(EVENTS_FILE), fork)
            .expect("fork log after append");
    assert_eq!(reread.last_event().expect("tip").seq, next);
}

fn append_test_title(store: &SessionStore, id: SessionId) -> u64 {
    store
        .append(
            id,
            None,
            test_origin(),
            EventPayload::SessionTitleCommitted {
                change: SessionTitleChange::UserSet {
                    title: SessionTitle::new("after fork").expect("title"),
                    client_rename_id: cookie_agent_protocol::ClientRenameId::new("after-fork")
                        .expect("rename id"),
                },
                input_through_seq: 1,
            },
        )
        .expect("append to fork")
        .seq
}

/// A fork closes its source's append handle; the source's next append opens
/// it again.
#[test]
fn fork_suspends_the_source_writer_until_its_next_append() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let attempt = start_test_attempt(&store, session_id);
    let log = store
        .get(session_id)
        .expect("session projection")
        .log
        .clone();
    let prepared = append_test_in_run_record(&store, session_id, &attempt);
    assert!(log.writer_is_open_for_test());
    let fork_id = store
        .fork(
            session_id,
            prepared.seq,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .expect("fork session");
    assert!(!log.writer_is_open_for_test());
    let copied = store.get(fork_id).expect("fork projection").log.events();
    assert!(copied.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ModelRequestPrepared { attempt_id, .. } if *attempt_id == attempt.attempt_id
    )));
    let reopened = append_test_in_run_record(&store, session_id, &attempt);
    assert!(log.writer_is_open_for_test());
    let durable = crate::events::load_jsonl::<serde_json::Value>(
        &store.session_dir(session_id).join("events.jsonl"),
    )
    .expect("read source event log");
    assert_eq!(
        durable.last().and_then(|event| event["seq"].as_u64()),
        Some(reopened.seq)
    );
}

#[cfg(unix)]
#[test]
fn unix_buffered_session_is_private_at_creation() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let session = store.session_dir(session_id);
    let month = session.parent().expect("month folder");

    for path in [
        data.clone(),
        data.join(SESSIONS_ROOT_DIR),
        month.to_owned(),
        session.clone(),
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    for path in [
        data.join(SESSIONS_ROOT_DIR).join(LAYOUT_MARKER_FILE),
        session.join("events.jsonl"),
        session.join(SESSION_META_FILE),
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(unix)]
#[test]
fn unix_session_reuses_preexisting_loose_modes() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let session = store.session_dir(session_id);
    let month = session.parent().expect("month folder").to_owned();
    let directories = [
        data.clone(),
        data.join(SESSIONS_ROOT_DIR),
        month,
        session.clone(),
    ];
    let files = [
        data.join(SESSIONS_ROOT_DIR).join(LAYOUT_MARKER_FILE),
        session.join("events.jsonl"),
        session.join(SESSION_META_FILE),
    ];
    for path in &directories {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for path in &files {
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    drop(store);

    let reopened = SessionStore::open(&data, &cwd).unwrap();
    reopened.get(session_id).expect("loose existing session");
    for path in directories {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    for path in files {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}

#[test]
fn replayed_stamps_keep_footer_and_session_cost_equal_across_pricing_changes() {
    let temp = private_tempdir();
    let path = temp.path().join("events.jsonl");
    let session_id = SessionId::new_v7();
    let run_id = RunId::new_v7();
    let attempt_id = AttemptId::new_v7();
    let agent = crate::test_support::agent_snapshot("test", AgentMode::Primary);
    let selection = crate::test_support::run_selection("test");
    let binding = agent.fallback_chain[0].decode().expect("test binding");
    let resolved_model = crate::bindings::wire_resolved(&binding);
    let runtime_revision = RuntimeRevision::new(format!("sha256:{}", "1".repeat(64))).unwrap();
    let catalog_revision = CatalogRevision::new(format!("sha256:{}", "2".repeat(64))).unwrap();
    let provider_state_revision =
        ProviderStateRevision::new(format!("sha256:{}", "3".repeat(64))).unwrap();
    let model_revision = ModelRevision::new(format!("sha256:{}", "4".repeat(64))).unwrap();
    let agent_revision = AgentRevision::new(format!("sha256:{}", "5".repeat(64))).unwrap();
    let recipe_registry_revision =
        RecipeRegistryRevision::new(format!("sha256:{}", "6".repeat(64))).unwrap();
    let log = crate::events::EventLog::create(
        path.clone(),
        session_id,
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: SessionOrigin::Root,
            cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
            creation_selection: selection.clone(),
            creation_agent: Some(Box::new(agent.clone())),
            revisions: cookie_agent_protocol::RuntimeRevisions {
                runtime_revision: runtime_revision.clone(),
                catalog_revision: catalog_revision.clone(),
                provider_state_revision: provider_state_revision.clone(),
                model_revision: model_revision.clone(),
                agent_revision: agent_revision.clone(),
                recipe_registry_revision: recipe_registry_revision.clone(),
                manifest_revision: binding.manifest_revision.clone(),
            },
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new("usage-replay").unwrap(),
            selection,
            agent: Some(Box::new(agent.clone())),
            revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                runtime_revision,
                catalog_revision,
                provider_state_revision,
                model_revision,
                agent_revision,
                recipe_registry_revision,
                manifest_revision: binding.manifest_revision.clone(),
            }),
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::UserInputSubmitted {
            content: "question".into(),
            client_input_id: None,
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelAttemptStarted {
            attempt_id,
            attempt_ordinal: 1,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint: agent.prompt_fingerprint.clone(),
        },
    )
    .unwrap();
    let usage = Usage {
        input_tokens: Some(120),
        input_tokens_no_cache: Some(70),
        input_tokens_cache_read: Some(40),
        input_tokens_cache_write: Some(10),
        output_tokens: Some(30),
        ..Usage::default()
    };
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelTurnCommitted {
            attempt_id,
            model_turn_seq: 1,
            resolved_model: resolved_model.clone(),
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: Vec::new(),
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Stop,
                usage: usage.clone(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )
    .unwrap();
    let usage_event = log
        .append(
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::ModelUsageRecorded {
                cache_ttl: None,
                model_turn_seq: 1,
                agent_id: agent.agent.clone(),
                resolved_model,
                usage,
                estimated_cost_pico_usd: Some(123_456_789_000),
            },
        )
        .unwrap();
    let through_seq = usage_event.seq;
    drop(log);

    let source_json = fs::read_to_string(&path).unwrap();
    let rewrite = |session_id: SessionId, stamp: Option<u64>| {
        source_json
            .lines()
            .map(|line| {
                let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["session_id"] = serde_json::json!(session_id);
                if value["payload"]["type"] == "model_usage_recorded" {
                    let payload = value["payload"].as_object_mut().unwrap();
                    payload.insert(
                        "estimated_cost_pico_usd".into(),
                        serde_json::to_value(stamp).unwrap(),
                    );
                }
                serde_json::to_string(&value).unwrap()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    let reopened = crate::events::EventLog::open(path, session_id).unwrap();
    // The TUI footer reducer sums these same durable pico-USD stamps.
    let footer_pico_usd = reopened
        .events()
        .iter()
        .filter_map(|event| match event.payload {
            EventPayload::ModelUsageRecorded {
                estimated_cost_pico_usd,
                ..
            } => estimated_cost_pico_usd,
            _ => None,
        })
        .sum::<u64>();
    let rebuilt = projection(reopened).unwrap();
    assert_eq!(rebuilt.usage_rollup.request_count, 1);
    assert_eq!(rebuilt.usage_rollup.input_tokens, 120);
    assert_eq!(rebuilt.usage_rollup.output_tokens, 30);
    assert_eq!(rebuilt.usage_rollup.cache_read_tokens, 40);
    assert_eq!(rebuilt.usage_rollup.cache_write_tokens, 10);
    let expected = Some(footer_pico_usd as f64 / 1_000_000_000_000.0);
    assert_eq!(
        crate::usage::with_pricing(rebuilt.usage_rollup.clone()).estimated_cost_usd,
        expected
    );

    let cwd = temp.path().join("fork-cwd");
    let data = temp.path().join("fork-data");
    create_private_test_dir_all(&cwd);
    let seed = SessionStore::open(&data, &cwd).unwrap();
    let sessions_dir = seed.sessions_dir_path().to_owned();
    drop(seed);
    let stamped_source = SessionId::new_v7();
    let unpriced_source = SessionId::new_v7();
    for (source_id, contents) in [
        (
            stamped_source,
            rewrite(stamped_source, Some(123_456_789_000)),
        ),
        (unpriced_source, rewrite(unpriced_source, None)),
    ] {
        let directory = super::root_dir_in(&sessions_dir, source_id);
        create_private_test_dir_all(&directory);
        write_private_test_file(&directory.join("events.jsonl"), contents);
        // The log names the blobs it wrote beside it, the agent's fallback
        // chain among them.
        fn copy(from: &Path, to: &Path) {
            create_private_test_dir_all(to);
            for entry in fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                if entry.path().is_dir() {
                    copy(&entry.path(), &to.join(entry.file_name()));
                } else {
                    fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
                }
            }
        }
        copy(
            &temp.path().join(crate::events::blobs::BLOBS_DIR),
            &directory.join(crate::events::blobs::BLOBS_DIR),
        );
    }
    let store = SessionStore::open(&data, &cwd).unwrap();
    let stamped_fork = store
        .fork(
            stamped_source,
            through_seq,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .unwrap();
    let unpriced_fork = store
        .fork(
            unpriced_source,
            through_seq,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .unwrap();
    assert_eq!(
        crate::usage::with_pricing(store.get(stamped_fork).unwrap().usage_rollup.clone())
            .estimated_cost_usd,
        expected
    );
    assert_eq!(
        crate::usage::with_pricing(store.get(unpriced_fork).unwrap().usage_rollup.clone())
            .estimated_cost_usd,
        None
    );
    assert_eq!(
        crate::usage::with_pricing(rebuilt.usage_rollup.clone()).estimated_cost_usd,
        expected
    );
}

#[test]
fn internal_usage_is_once_per_fallback_phase_and_all_kinds_survive_reopen() {
    let temp = private_tempdir();
    let path = temp.path().join("internal-usage-events.jsonl");
    let session_id = SessionId::new_v7();
    let run_id = RunId::new_v7();
    let owner = crate::test_support::agent_snapshot("test", AgentMode::Primary);
    let selection = crate::test_support::run_selection("test");
    let binding = owner.fallback_chain[0].decode().expect("test binding");
    let resolved_model = crate::bindings::wire_resolved(&binding);
    let fallback_model =
        crate::bindings::wire_resolved(&crate::test_support::model_binding_named("fallback-one"));
    let revision = |value: char| format!("sha256:{}", value.to_string().repeat(64));
    let runtime_revision = RuntimeRevision::new(revision('1')).unwrap();
    let catalog_revision = CatalogRevision::new(revision('2')).unwrap();
    let provider_state_revision = ProviderStateRevision::new(revision('3')).unwrap();
    let model_revision = ModelRevision::new(revision('4')).unwrap();
    let agent_revision = AgentRevision::new(revision('5')).unwrap();
    let recipe_registry_revision = RecipeRegistryRevision::new(revision('6')).unwrap();
    let log = crate::events::EventLog::create(
        path.clone(),
        session_id,
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: SessionOrigin::Root,
            cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
            creation_selection: selection.clone(),
            creation_agent: Some(Box::new(owner.clone())),
            revisions: cookie_agent_protocol::RuntimeRevisions {
                runtime_revision: runtime_revision.clone(),
                catalog_revision: catalog_revision.clone(),
                provider_state_revision: provider_state_revision.clone(),
                model_revision: model_revision.clone(),
                agent_revision: agent_revision.clone(),
                recipe_registry_revision: recipe_registry_revision.clone(),
                manifest_revision: binding.manifest_revision.clone(),
            },
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new("internal-usage-replay").unwrap(),
            selection,
            agent: Some(Box::new(owner)),
            revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                runtime_revision,
                catalog_revision,
                provider_state_revision,
                model_revision,
                agent_revision,
                recipe_registry_revision,
                manifest_revision: binding.manifest_revision.clone(),
            }),
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        },
    )
    .unwrap();

    let kinds = [
        (
            InternalAgentKind::Approval,
            cookie_agent_config::BUILT_IN_APPROVAL_AGENT_ID,
        ),
        (
            InternalAgentKind::ContextCompaction,
            cookie_agent_config::BUILT_IN_COMPACTION_AGENT_ID,
        ),
        (
            InternalAgentKind::SessionTitle,
            cookie_agent_config::BUILT_IN_TITLE_AGENT_ID,
        ),
    ];
    for (index, (kind, agent_name)) in kinds.into_iter().enumerate() {
        let invocation_id = InternalAgentInvocationId::new_v7();
        let internal_run_id = InternalAgentRunId::new_v7();
        let agent_id = AgentId::new(agent_name).unwrap();
        log.append(
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::InternalAgentStarted {
                invocation_id,
                internal_run_id,
                kind,
                backend: InternalAgentBackend::Model {
                    resolved_model: resolved_model.clone(),
                },
                call: SafeInternalAgentCall {
                    name: SafeCode::new("internal").unwrap(),
                    input_summary: SafeDisplayText::new("bounded input").unwrap(),
                    input_digest: Sha256Digest::of_bytes(b"input"),
                },
            },
        )
        .unwrap();
        let usage = Usage {
            input_tokens: Some(100 + index as u64),
            input_tokens_cache_read: Some(0),
            output_tokens: Some(10),
            output_tokens_reasoning: Some(0),
            ..Usage::default()
        };
        log.append(
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::InternalAgentUsageRecorded {
                internal_run_id,
                kind,
                agent_id: agent_id.clone(),
                resolved_model: resolved_model.clone(),
                usage: usage.clone(),
                estimated_cost_pico_usd: None,
            },
        )
        .unwrap();
        if index == 0 {
            assert!(
                log.append(
                    Some(run_id),
                    cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                    EventPayload::InternalAgentUsageRecorded {
                        internal_run_id,
                        kind,
                        agent_id: agent_id.clone(),
                        resolved_model: resolved_model.clone(),
                        usage: usage.clone(),
                        estimated_cost_pico_usd: None,
                    },
                )
                .is_err()
            );
            let failure = || InternalAgentFailure {
                code: SafeCode::new("fallback").unwrap(),
                message: SafeErrorMessage::new("test fallback").unwrap(),
                retryable: true,
                model_error: None,
            };
            log.append(
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::InternalAgentFallback {
                    invocation_id,
                    internal_run_id,
                    kind,
                    from: InternalAgentBackend::Model {
                        resolved_model: resolved_model.clone(),
                    },
                    to: InternalAgentBackend::Model {
                        resolved_model: fallback_model.clone(),
                    },
                    failure: failure(),
                    attempts: 1,
                },
            )
            .unwrap();
            log.append(
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::InternalAgentUsageRecorded {
                    internal_run_id,
                    kind,
                    agent_id: agent_id.clone(),
                    resolved_model: fallback_model.clone(),
                    usage: usage.clone(),
                    estimated_cost_pico_usd: None,
                },
            )
            .unwrap();
            log.append(
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::InternalAgentFallback {
                    invocation_id,
                    internal_run_id,
                    kind,
                    from: InternalAgentBackend::Model {
                        resolved_model: fallback_model.clone(),
                    },
                    to: InternalAgentBackend::Model {
                        resolved_model: resolved_model.clone(),
                    },
                    failure: failure(),
                    attempts: 2,
                },
            )
            .unwrap();
            log.append(
                Some(run_id),
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::InternalAgentUsageRecorded {
                    internal_run_id,
                    kind,
                    agent_id: agent_id.clone(),
                    resolved_model: resolved_model.clone(),
                    usage,
                    estimated_cost_pico_usd: None,
                },
            )
            .unwrap();
        }
        log.append(
            Some(run_id),
            cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
            EventPayload::internal_agent_finished(
                invocation_id,
                internal_run_id,
                kind,
                cookie_agent_protocol::InternalAgentOutcome::Completed {
                    result: SafeInternalAgentResult {
                        output_summary: SafeDisplayText::new("validated output").unwrap(),
                        output_digest: Sha256Digest::of_bytes(b"output"),
                    },
                },
            ),
        )
        .unwrap();
    }
    drop(log);

    let raw = fs::read_to_string(&path).unwrap();
    assert_eq!(
        raw.lines()
            .filter(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["payload"]["type"] == "internal_agent_usage_recorded"
                    && value["payload"]["estimated_cost_pico_usd"].is_null()
            })
            .count(),
        5
    );
    let reopened = crate::events::EventLog::open(path, session_id).unwrap();
    let rebuilt = projection(reopened).unwrap();
    assert_eq!(rebuilt.usage_rollup.request_count, 5);
    assert_eq!(rebuilt.usage_rollup.input_tokens, 503);
    assert_eq!(
        crate::usage::with_pricing(rebuilt.usage_rollup.clone()).estimated_cost_usd,
        None
    );
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn fuzz_origin() -> cookie_agent_protocol::EventOrigin {
    cookie_agent_protocol::EventOrigin::new("engine:fuzz").expect("fuzz origin")
}

/// Extracts the run id, resolved model, agent id, prompt fingerprint, and a
/// reusable RunStarted payload from a session created by
/// `persist_test_session`.
fn fuzz_scaffolding(
    store: &SessionStore,
    session_id: SessionId,
) -> (
    RunId,
    cookie_agent_protocol::ResolvedModelRef,
    AgentId,
    Sha256Digest,
    EventPayload,
) {
    let projection = store.get(session_id).expect("session projection");
    projection
        .log
        .event_snapshot()
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::RunStarted { agent, .. } => Some((
                event.run_id.expect("run id"),
                agent
                    .as_deref()
                    .expect("a format-8 snapshot")
                    .selected_suffix()[0]
                    .resolved
                    .clone(),
                agent.as_deref().expect("a format-8 snapshot").agent.clone(),
                agent
                    .as_deref()
                    .expect("a format-8 snapshot")
                    .prompt_fingerprint
                    .clone(),
                event.payload.clone(),
            )),
            _ => None,
        })
        .expect("run started event")
}

fn fuzz_tool_owner(turn_seq: u64, label: &str) -> cookie_agent_protocol::AssistantToolCallRef {
    cookie_agent_protocol::AssistantToolCallRef {
        model_turn_seq: turn_seq,
        content_index: 0,
        model_call_id: cookie_agent_protocol::ModelCallId::new(label).expect("model call id"),
        provider_item_id: None,
    }
}

#[test]
fn appends_fold_in_place() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let (run_id, resolved_model, _, prompt_fingerprint, _) = fuzz_scaffolding(&store, session_id);
    let attempt_id = AttemptId::new_v7();
    store
        .append(
            session_id,
            Some(run_id),
            fuzz_origin(),
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model,
                prompt_fingerprint,
            },
        )
        .expect("start attempt");
    let before = super::projection_fold_count();
    for kind in [
        cookie_agent_protocol::StreamedOutputKind::Reasoning,
        cookie_agent_protocol::StreamedOutputKind::Text,
        cookie_agent_protocol::StreamedOutputKind::Reasoning,
    ] {
        store
            .append(
                session_id,
                Some(run_id),
                fuzz_origin(),
                EventPayload::ModelOutputStarted { attempt_id, kind },
            )
            .expect("output mark");
    }
    assert_eq!(
        super::projection_fold_count(),
        before,
        "stream records must not rebuild the projection"
    );
    store
        .append(
            session_id,
            Some(run_id),
            fuzz_origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
        .expect("complete run");
    assert_eq!(
        super::projection_fold_count(),
        before,
        "a terminal run event folds in place"
    );
}

#[test]
fn incremental_projection_matches_full_fold_across_random_event_streams() {
    for seed in [7_u64, 42, 0x5EED_5EED, 999_331] {
        run_projection_fuzz(seed, 400);
    }
}

/// Drives a pseudo-random event stream through a real SessionStore. The
/// `append_with_mode` test assertion re-folds the log after every append
/// and compares it against the resident projection, so each step is a
/// differential check; this test additionally pins that no append needs a
/// full fold.
fn run_projection_fuzz(seed: u64, steps: usize) {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let (mut run_id, resolved_model, agent_id, prompt_fingerprint, run_started) =
        fuzz_scaffolding(&store, session_id);
    let mut attempt_id = AttemptId::new_v7();
    store
        .append(
            session_id,
            Some(run_id),
            fuzz_origin(),
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: resolved_model.clone(),
                prompt_fingerprint: prompt_fingerprint.clone(),
            },
        )
        .expect("start attempt");

    let mut rng = XorShift(seed | 1);
    let mut next_turn_seq = 1_u64;
    let mut next_attempt_ordinal = 2_u32;
    let mut callable_owners: Vec<cookie_agent_protocol::AssistantToolCallRef> = Vec::new();
    let mut open_tools: Vec<(ToolCallId, cookie_agent_protocol::AssistantToolCallRef)> = Vec::new();
    let folds_before = super::projection_fold_count();
    let append = |store: &SessionStore, run: Option<RunId>, payload: EventPayload| {
        store
            .append(session_id, run, fuzz_origin(), payload)
            .expect("fuzz append");
    };

    for step in 0..steps {
        let roll = rng.below(100);
        match roll {
            // ~45%: text output marks (fold-ignored).
            0..=44 => append(
                &store,
                Some(run_id),
                EventPayload::ModelOutputStarted {
                    attempt_id,
                    kind: cookie_agent_protocol::StreamedOutputKind::Text,
                },
            ),
            // ~15%: reasoning output marks (fold-ignored).
            45..=59 => append(
                &store,
                Some(run_id),
                EventPayload::ModelOutputStarted {
                    attempt_id,
                    kind: cookie_agent_protocol::StreamedOutputKind::Reasoning,
                },
            ),
            // ~15%: more text output marks (fold-ignored).
            60..=74 => append(
                &store,
                Some(run_id),
                EventPayload::ModelOutputStarted {
                    attempt_id,
                    kind: cookie_agent_protocol::StreamedOutputKind::Text,
                },
            ),
            // ~5%: committed model turn carrying one tool-call part, plus
            // its usage record. The part gives later tool starts
            // a valid owner.
            75..=79 => {
                let turn_seq = next_turn_seq;
                next_turn_seq += 1;
                let owner = fuzz_tool_owner(turn_seq, &format!("fuzz-mc-{turn_seq}"));
                append(
                    &store,
                    Some(run_id),
                    EventPayload::ModelTurnCommitted {
                        attempt_id,
                        model_turn_seq: turn_seq,
                        resolved_model: resolved_model.clone(),
                        input_through_seq: 1,
                        turn: PersistedModelTurn {
                            content: vec![
                                cookie_agent_protocol::PersistedAssistantPart::ToolCall {
                                    id: owner.model_call_id.clone(),
                                    provider_item_id: None,
                                    name: SafeCode::new("fuzz_tool").expect("tool name"),
                                    input: serde_json::json!({}),
                                    raw_input: None,
                                    metadata: None,
                                },
                            ],
                            provider_options: BTreeMap::new(),
                            finish_reason: ModelFinishReason::ToolCalls,
                            usage: Usage::default(),
                            response_metadata: BTreeMap::new(),
                            provider_metadata: BTreeMap::new(),
                            native_replay: None,
                        },
                        warnings: Vec::new(),
                        prefix_fingerprint: None,
                    },
                );
                callable_owners.push(owner);
                append(
                    &store,
                    Some(run_id),
                    EventPayload::ModelUsageRecorded {
                        cache_ttl: None,
                        model_turn_seq: turn_seq,
                        agent_id: agent_id.clone(),
                        resolved_model: resolved_model.clone(),
                        usage: Usage::default(),
                        estimated_cost_pico_usd: None,
                    },
                );
                // A committed turn is terminal for its attempt; stream the
                // next deltas under a fresh attempt.
                attempt_id = AttemptId::new_v7();
                store
                    .append(
                        session_id,
                        Some(run_id),
                        fuzz_origin(),
                        EventPayload::ModelAttemptStarted {
                            attempt_id,
                            attempt_ordinal: next_attempt_ordinal,
                            fallback_index: 0,
                            retry_ordinal: 0,
                            resolved_model: resolved_model.clone(),
                            prompt_fingerprint: prompt_fingerprint.clone(),
                        },
                    )
                    .expect("start attempt");
                next_attempt_ordinal += 1;
            }
            // ~5%: tool call start against a committed tool-call owner.
            80..=84 => {
                if let Some(owner) = callable_owners.pop() {
                    let tool_call_id = ToolCallId::new_v7();
                    append(
                        &store,
                        Some(run_id),
                        EventPayload::ToolCallStarted {
                            start: cookie_agent_protocol::ToolCallStart {
                                background: false,
                                output: Default::default(),
                                tool_call_id,
                                owner: owner.clone(),
                                presentation: crate::test_support::base_presentation(
                                    cookie_agent_protocol::PreparedPresentation::new(
                                        SafeDisplayText::new("fuzz tool").expect("title"),
                                        None,
                                    ),
                                ),
                                operation_fingerprint: serde_json::from_value(serde_json::json!({
                                    "digest": Sha256Digest::of_bytes(b"fuzz operation")
                                }))
                                .expect("operation fingerprint"),
                            },
                        },
                    );
                    open_tools.push((tool_call_id, owner));
                } else {
                    append(
                        &store,
                        Some(run_id),
                        EventPayload::ModelOutputStarted {
                            attempt_id,
                            kind: cookie_agent_protocol::StreamedOutputKind::Text,
                        },
                    );
                }
            }
            // ~5%: tool call termination.
            85..=89 => {
                if let Some((tool_call_id, owner)) = open_tools.pop() {
                    append(
                        &store,
                        Some(run_id),
                        EventPayload::ToolCallTerminated {
                            termination: cookie_agent_protocol::ToolCallTermination {
                                tool_call_id,
                                owner,
                                outcome: cookie_agent_protocol::ToolTerminationOutcome::Failed,
                                result: None,
                                error: Some(cookie_agent_protocol::SafeToolError {
                                    code: SafeCode::new("fuzz_failed").expect("code"),
                                    message: SafeErrorMessage::new("fuzz failed").expect("message"),
                                }),
                                presentation: None,
                            },
                        },
                    );
                } else {
                    append(
                        &store,
                        Some(run_id),
                        EventPayload::ModelOutputStarted {
                            attempt_id,
                            kind: cookie_agent_protocol::StreamedOutputKind::Reasoning,
                        },
                    );
                }
            }
            // ~3%: titles, overlays, user input.
            90..=92 => match rng.below(3) {
                0 => append(
                    &store,
                    None,
                    EventPayload::SessionTitleCommitted {
                        change: SessionTitleChange::UserSet {
                            title: SessionTitle::new(format!("fuzz title {step}")).expect("title"),
                            client_rename_id: cookie_agent_protocol::ClientRenameId::new(format!(
                                "fuzz-rename-{seed}-{step}"
                            ))
                            .expect("rename id"),
                        },
                        input_through_seq: 1,
                    },
                ),
                1 => append(
                    &store,
                    None,
                    EventPayload::SessionPermissionOverlaySet {
                        overlay: SessionPermissionOverlay::default(),
                    },
                ),
                _ => append(
                    &store,
                    Some(run_id),
                    EventPayload::UserInputSubmitted {
                        content: format!("follow-up {step}").into(),
                        client_input_id: None,
                    },
                ),
            },
            // ~2%: complete the run and start a fresh one.
            // Tool owners are per-run state; model turn sequences are
            // session-global and stay contiguous across runs and reverts.
            93..=94 => {
                append(
                    &store,
                    Some(run_id),
                    EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
                );
                run_id = RunId::new_v7();
                attempt_id = AttemptId::new_v7();
                next_attempt_ordinal = 2;
                callable_owners.clear();
                open_tools.clear();
                append(&store, Some(run_id), run_started.clone());
                store
                    .append(
                        session_id,
                        Some(run_id),
                        fuzz_origin(),
                        EventPayload::ModelAttemptStarted {
                            attempt_id,
                            attempt_ordinal: 1,
                            fallback_index: 0,
                            retry_ordinal: 0,
                            resolved_model: resolved_model.clone(),
                            prompt_fingerprint: prompt_fingerprint.clone(),
                        },
                    )
                    .expect("start attempt");
            }
            // ~5%: user input on the current run.
            _ => append(
                &store,
                Some(run_id),
                EventPayload::UserInputSubmitted {
                    content: format!("input {seed}-{step}").into(),
                    client_input_id: None,
                },
            ),
        }
    }

    assert_eq!(
        super::projection_fold_count(),
        folds_before,
        "seed {seed}: every append folds in place"
    );
}

/// Folds a priced turn followed by a usage-less commit that finishes with
/// `finish_reason` and is then abandoned.
fn usage_rollup_after_a_usage_less_commit(
    finish_reason: ModelFinishReason,
) -> super::SessionProjection {
    let temp = private_tempdir();
    let path = temp.path().join("events.jsonl");
    let session_id = SessionId::new_v7();
    let run_id = RunId::new_v7();
    let agent = crate::test_support::agent_snapshot("test", AgentMode::Primary);
    let selection = crate::test_support::run_selection("test");
    let binding = agent.fallback_chain[0].decode().expect("test binding");
    let resolved_model = crate::bindings::wire_resolved(&binding);
    let revision = |value: char| format!("sha256:{}", value.to_string().repeat(64));
    let runtime_revision = RuntimeRevision::new(revision('1')).unwrap();
    let catalog_revision = CatalogRevision::new(revision('2')).unwrap();
    let provider_state_revision = ProviderStateRevision::new(revision('3')).unwrap();
    let model_revision = ModelRevision::new(revision('4')).unwrap();
    let agent_revision = AgentRevision::new(revision('5')).unwrap();
    let recipe_registry_revision = RecipeRegistryRevision::new(revision('6')).unwrap();
    let log = crate::events::EventLog::create(
        path.clone(),
        session_id,
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: SessionOrigin::Root,
            cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
            creation_selection: selection.clone(),
            creation_agent: Some(Box::new(agent.clone())),
            revisions: cookie_agent_protocol::RuntimeRevisions {
                runtime_revision: runtime_revision.clone(),
                catalog_revision: catalog_revision.clone(),
                provider_state_revision: provider_state_revision.clone(),
                model_revision: model_revision.clone(),
                agent_revision: agent_revision.clone(),
                recipe_registry_revision: recipe_registry_revision.clone(),
                manifest_revision: binding.manifest_revision.clone(),
            },
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::RunStarted {
            client_run_id: ClientRunId::new("aborted-usage-rollup").unwrap(),
            selection,
            agent: Some(Box::new(agent.clone())),
            revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                runtime_revision,
                catalog_revision,
                provider_state_revision,
                model_revision,
                agent_revision,
                recipe_registry_revision,
                manifest_revision: binding.manifest_revision.clone(),
            }),
            internal_agents: crate::test_support::internal_agent_definitions(),
            input_through_seq: 1,
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::UserInputSubmitted {
            content: "question".into(),
            client_input_id: None,
        },
    )
    .unwrap();
    let usage = Usage {
        input_tokens: Some(120),
        output_tokens: Some(30),
        ..Usage::default()
    };
    let priced_attempt = AttemptId::new_v7();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelAttemptStarted {
            attempt_id: priced_attempt,
            attempt_ordinal: 1,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint: agent.prompt_fingerprint.clone(),
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelTurnCommitted {
            attempt_id: priced_attempt,
            model_turn_seq: 1,
            resolved_model: resolved_model.clone(),
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: Vec::new(),
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Stop,
                usage: usage.clone(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelUsageRecorded {
            cache_ttl: None,
            model_turn_seq: 1,
            agent_id: agent.agent.clone(),
            resolved_model: resolved_model.clone(),
            usage,
            estimated_cost_pico_usd: Some(1_000_000_000_000),
        },
    )
    .unwrap();
    // An interrupted attempt commits a turn with no observed usage and never
    // records usage for it. It must not contribute a request or an unpriced
    // observation.
    let aborted_attempt = AttemptId::new_v7();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelAttemptStarted {
            attempt_id: aborted_attempt,
            attempt_ordinal: 2,
            fallback_index: 0,
            retry_ordinal: 0,
            resolved_model: resolved_model.clone(),
            prompt_fingerprint: agent.prompt_fingerprint.clone(),
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::ModelTurnCommitted {
            attempt_id: aborted_attempt,
            model_turn_seq: 2,
            resolved_model,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: Vec::new(),
                provider_options: BTreeMap::new(),
                finish_reason,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )
    .unwrap();
    log.append(
        Some(run_id),
        cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
        EventPayload::AttemptAbandoned {
            attempt_id: aborted_attempt,
            model_error: None,
        },
    )
    .unwrap();
    drop(log);

    let reopened = crate::events::EventLog::open(path, session_id).unwrap();
    projection(reopened).unwrap()
}

#[test]
fn aborted_commit_without_usage_does_not_poison_the_usage_rollup() {
    let rebuilt = usage_rollup_after_a_usage_less_commit(ModelFinishReason::Aborted);
    assert_eq!(
        rebuilt.usage_rollup.request_count, 1,
        "the aborted commit records no request"
    );
    assert_eq!(rebuilt.usage_rollup.input_tokens, 120);
    assert_eq!(rebuilt.usage_rollup.output_tokens, 30);
    let priced = crate::usage::with_pricing(rebuilt.usage_rollup.clone());
    assert_eq!(
        priced.estimated_cost_usd,
        Some(1.0),
        "the priced turn keeps the session cost visible"
    );
}

#[test]
fn completed_commit_without_usage_still_counts_as_an_unpriced_request() {
    // Only an interrupt is exempt: a provider that finished a turn without
    // reporting usage leaves the session cost unknown rather than understated.
    let rebuilt = usage_rollup_after_a_usage_less_commit(ModelFinishReason::Stop);
    assert_eq!(rebuilt.usage_rollup.request_count, 2);
    let priced = crate::usage::with_pricing(rebuilt.usage_rollup.clone());
    assert_eq!(priced.estimated_cost_usd, None);
}

/// Appends one realistic run to `session_id`: a user input followed by
/// `turns` model turns, each with streamed-output marks, a committed turn
/// carrying text and two tool calls, its usage record, and both calls'
/// start and termination. Returns the next model turn sequence.
#[allow(clippy::too_many_arguments)]
fn append_realistic_run(
    store: &SessionStore,
    session_id: SessionId,
    run_id: RunId,
    run_started: Option<&EventPayload>,
    resolved_model: &cookie_agent_protocol::ResolvedModelRef,
    agent_id: &AgentId,
    prompt_fingerprint: &Sha256Digest,
    mut next_turn_seq: u64,
    turns: usize,
    tool_output: Option<&str>,
    mut on_append: impl FnMut(&cookie_agent_protocol::StoredEvent, std::time::Duration),
) -> u64 {
    let mut append = |run: Option<RunId>, payload: EventPayload| {
        let started = std::time::Instant::now();
        let event = store
            .append(session_id, run, fuzz_origin(), payload)
            .expect("realistic append");
        on_append(&event, started.elapsed());
    };
    if let Some(run_started) = run_started {
        append(Some(run_id), run_started.clone());
        append(
            Some(run_id),
            EventPayload::UserInputSubmitted {
                content: "Please refactor the session store so appends stay cheap. "
                    .repeat(4)
                    .into(),
                client_input_id: None,
            },
        );
    }
    for turn in 0..turns {
        let attempt_id = AttemptId::new_v7();
        append(
            Some(run_id),
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal: u32::try_from(turn + 1).expect("ordinal"),
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: resolved_model.clone(),
                prompt_fingerprint: prompt_fingerprint.clone(),
            },
        );
        append(
            Some(run_id),
            EventPayload::ModelRequestPrepared {
                attempt_id,
                prompt_fingerprint: prompt_fingerprint.clone(),
            },
        );
        for kind in [
            cookie_agent_protocol::StreamedOutputKind::Reasoning,
            cookie_agent_protocol::StreamedOutputKind::Text,
        ] {
            append(
                Some(run_id),
                EventPayload::ModelOutputStarted { attempt_id, kind },
            );
        }
        let turn_seq = next_turn_seq;
        next_turn_seq += 1;
        let owners = (0..2_u32)
            .map(|index| cookie_agent_protocol::AssistantToolCallRef {
                model_turn_seq: turn_seq,
                content_index: index + 1,
                model_call_id: cookie_agent_protocol::ModelCallId::new(format!(
                    "call-{turn_seq}-{index}"
                ))
                .expect("model call id"),
                provider_item_id: None,
            })
            .collect::<Vec<_>>();
        let mut content = vec![cookie_agent_protocol::PersistedAssistantPart::Text {
            text: "I will read the file and then run the tests to confirm. ".repeat(16),
            metadata: None,
        }];
        content.extend(owners.iter().map(|owner| {
            cookie_agent_protocol::PersistedAssistantPart::ToolCall {
                id: owner.model_call_id.clone(),
                provider_item_id: None,
                name: SafeCode::new("read").expect("tool name"),
                input: serde_json::json!({
                    "path": "crates/engine/src/session/mod.rs",
                    "offset": 1200,
                    "limit": 400,
                }),
                raw_input: None,
                metadata: None,
            }
        }));
        let usage = Usage {
            input_tokens: Some(40_000),
            output_tokens: Some(600),
            ..Usage::default()
        };
        append(
            Some(run_id),
            EventPayload::ModelTurnCommitted {
                attempt_id,
                model_turn_seq: turn_seq,
                resolved_model: resolved_model.clone(),
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content,
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::ToolCalls,
                    usage: usage.clone(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        );
        append(
            Some(run_id),
            EventPayload::ModelUsageRecorded {
                cache_ttl: None,
                model_turn_seq: turn_seq,
                agent_id: agent_id.clone(),
                resolved_model: resolved_model.clone(),
                usage,
                estimated_cost_pico_usd: Some(1_000),
            },
        );
        for owner in owners {
            let tool_call_id = ToolCallId::new_v7();
            append(
                Some(run_id),
                EventPayload::ToolCallStarted {
                    start: cookie_agent_protocol::ToolCallStart {
                        background: false,
                        output: Default::default(),
                        tool_call_id,
                        owner: owner.clone(),
                        presentation: crate::test_support::base_presentation(
                            cookie_agent_protocol::PreparedPresentation::new(
                                SafeDisplayText::new("Read").expect("title"),
                                None,
                            ),
                        ),
                        operation_fingerprint: serde_json::from_value(serde_json::json!({
                            "digest": Sha256Digest::of_bytes(b"read operation")
                        }))
                        .expect("operation fingerprint"),
                    },
                },
            );
            append(
                Some(run_id),
                EventPayload::ToolCallTerminated {
                    termination: cookie_agent_protocol::ToolCallTermination {
                        tool_call_id,
                        owner,
                        outcome: cookie_agent_protocol::ToolTerminationOutcome::Completed,
                        result: Some(cookie_agent_protocol::PersistedToolResult {
                            title: SafeDisplayText::new("Read").expect("title"),
                            output: tool_output.map_or_else(
                                || {
                                    "    let value = compute(input)?; // a line of source\n"
                                        .repeat(40)
                                },
                                str::to_owned,
                            ),
                            display: Vec::new(),
                            background: None,
                            retained_output: None,
                            metadata: serde_json::Value::Null,
                            attachments: Vec::new(),
                            additional_messages: Vec::new(),
                            loaded_tools: Vec::new(),
                        }),
                        error: None,
                        presentation: None,
                    },
                },
            );
        }
    }
    append(
        Some(run_id),
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(Some(
            "Done: the refactor is in place and the tests pass.".into(),
        ))),
    );
    next_turn_seq
}

/// Commits one model turn of `run_id` under a fresh attempt, carrying
/// `usage` but no usage record.
#[allow(clippy::too_many_arguments)]
fn commit_turn_without_usage_record(
    store: &SessionStore,
    session_id: SessionId,
    run_id: RunId,
    attempt_ordinal: u32,
    model_turn_seq: u64,
    resolved_model: &cookie_agent_protocol::ResolvedModelRef,
    prompt_fingerprint: &Sha256Digest,
    usage: &Usage,
) {
    let attempt_id = AttemptId::new_v7();
    store
        .append(
            session_id,
            Some(run_id),
            fuzz_origin(),
            EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: resolved_model.clone(),
                prompt_fingerprint: prompt_fingerprint.clone(),
            },
        )
        .expect("start attempt");
    store
        .append(
            session_id,
            Some(run_id),
            fuzz_origin(),
            EventPayload::ModelTurnCommitted {
                attempt_id,
                model_turn_seq,
                resolved_model: resolved_model.clone(),
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content: vec![cookie_agent_protocol::PersistedAssistantPart::Text {
                        text: format!("turn {model_turn_seq}"),
                        metadata: None,
                    }],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Stop,
                    usage: usage.clone(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        )
        .expect("commit turn");
}

/// The resident projection is folded in place across whole runs, a
/// truncating revert, and usage records that arrive after another turn of
/// the same model; each append is also checked against a full fold by the
/// `append_with_mode` test assertion.
#[test]
fn in_place_projection_matches_a_full_fold_through_truncation_and_late_usage() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let (first_run, resolved_model, agent_id, prompt_fingerprint, run_started) =
        fuzz_scaffolding(&store, session_id);
    let mut run_end = Vec::new();
    let mut next_turn_seq = 1;
    for run in 0..3 {
        let run_id = if run == 0 { first_run } else { RunId::new_v7() };
        next_turn_seq = append_realistic_run(
            &store,
            session_id,
            run_id,
            (run > 0).then_some(&run_started),
            &resolved_model,
            &agent_id,
            &prompt_fingerprint,
            next_turn_seq,
            3,
            None,
            |_, _| {},
        );
        run_end.push(store.get(session_id).unwrap().meta.last_event_seq);
    }
    let folds = super::projection_fold_count();
    store
        .truncate(session_id, run_end[0])
        .expect("truncate to the first run");
    assert_eq!(super::projection_fold_count(), folds + 1);
    let truncated = store.get(session_id).unwrap();
    assert_eq!(truncated.runs.len(), 1);
    assert_eq!(truncated.meta.last_event_seq, run_end[0]);
    let next_turn_seq = truncated.log.physical_model_turns() + 1;
    drop(truncated);

    let run_id = RunId::new_v7();
    store
        .append(session_id, Some(run_id), fuzz_origin(), run_started.clone())
        .expect("start run");
    let usage = |input| Usage {
        input_tokens: Some(input),
        output_tokens: Some(7),
        ..Usage::default()
    };
    for (ordinal, turn_seq) in [(1, next_turn_seq), (2, next_turn_seq + 1)] {
        commit_turn_without_usage_record(
            &store,
            session_id,
            run_id,
            ordinal,
            turn_seq,
            &resolved_model,
            &prompt_fingerprint,
            &usage(100 * turn_seq),
        );
    }
    let folds = super::projection_fold_count();
    let record_usage = |turn_seq: u64| {
        store
            .append(
                session_id,
                Some(run_id),
                fuzz_origin(),
                EventPayload::ModelUsageRecorded {
                    cache_ttl: None,
                    model_turn_seq: turn_seq,
                    agent_id: agent_id.clone(),
                    resolved_model: resolved_model.clone(),
                    usage: usage(100 * turn_seq),
                    estimated_cost_pico_usd: Some(turn_seq),
                },
            )
            .expect("record usage");
    };
    record_usage(next_turn_seq + 1);
    assert_eq!(
        super::projection_fold_count(),
        folds,
        "the newest provisional turn is taken back out in place"
    );
    record_usage(next_turn_seq);
    assert_eq!(
        super::projection_fold_count(),
        folds + 1,
        "a usage record behind a later observation of its model refolds"
    );
    commit_turn_without_usage_record(
        &store,
        session_id,
        run_id,
        3,
        next_turn_seq + 2,
        &resolved_model,
        &prompt_fingerprint,
        &usage(100 * (next_turn_seq + 2)),
    );
    record_usage(next_turn_seq + 2);
    assert_eq!(super::projection_fold_count(), folds + 1);
    store
        .append(
            session_id,
            Some(run_id),
            fuzz_origin(),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(Some(
                "done".into(),
            ))),
        )
        .expect("complete run");

    let resident = store.get(session_id).unwrap();
    let reference = super::projection_fold(resident.log.clone()).expect("reference fold");
    super::assert_projection_equivalent(&resident, &reference);
    assert_eq!(resident.usage_rollup.request_count, 3 + 3);
    assert_eq!(read_test_meta_cache(&store, session_id), resident.meta);
}

/// Timing probe, not a regression gate: grows one persisted session to
/// ~20k events of a realistic mix and reports the append cost near the
/// tail, plus fork and cold-reopen costs of the result. Run with
/// `cargo test --release -p cookie-agent-engine -- --ignored --nocapture
/// session_append_timing` (set `TMPDIR` to pick the filesystem).
#[test]
#[ignore = "timing probe; run manually"]
fn session_append_timing() {
    const TARGET_EVENTS: u64 = 20_000;
    const TURNS_PER_RUN: usize = 8;
    super::skip_reference_fold();
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let (mut run_id, resolved_model, agent_id, prompt_fingerprint, run_started) =
        fuzz_scaffolding(&store, session_id);
    let mut next_turn_seq = 1;
    let mut first_run = true;
    let mut last_seq = 0;
    let mut tail = Vec::new();
    let total = std::time::Instant::now();
    while last_seq < TARGET_EVENTS {
        next_turn_seq = append_realistic_run(
            &store,
            session_id,
            run_id,
            (!first_run).then_some(&run_started),
            &resolved_model,
            &agent_id,
            &prompt_fingerprint,
            next_turn_seq,
            TURNS_PER_RUN,
            None,
            |event, elapsed| {
                last_seq = event.seq;
                if event.seq + 1_000 > TARGET_EVENTS {
                    tail.push(elapsed);
                }
            },
        );
        first_run = false;
        run_id = RunId::new_v7();
    }
    let total = total.elapsed();
    tail.sort();
    let tail_mean = tail.iter().sum::<std::time::Duration>() / tail.len() as u32;
    let tail_p50 = tail[tail.len() / 2];
    let tail_p99 = tail[tail.len() * 99 / 100];
    let log_bytes = fs::metadata(store.session_dir(session_id).join(EVENTS_FILE))
        .expect("log metadata")
        .len();

    let fork = std::time::Instant::now();
    store
        .fork(session_id, last_seq, test_origin())
        .expect("fork at tip");
    let fork = fork.elapsed();

    let scan = std::time::Instant::now();
    let bytes = fs::read(store.session_dir(session_id).join(EVENTS_FILE)).expect("read log");
    let kept = crate::events::scanned_cut_length(&bytes, last_seq / 2);
    let scan = scan.elapsed();
    let revert = std::time::Instant::now();
    store
        .truncate(session_id, last_seq / 2)
        .expect("revert to half");
    let revert = revert.elapsed();
    assert_eq!(
        fs::metadata(store.session_dir(session_id).join(EVENTS_FILE))
            .expect("log metadata")
            .len(),
        kept
    );

    drop(store);
    let reopen = std::time::Instant::now();
    let store = SessionStore::open(&data, &cwd).unwrap();
    store.get(session_id).expect("cold get");
    let cold_get = reopen.elapsed();
    let resume = std::time::Instant::now();
    let adoption_lock = store.adoption_lock(session_id);
    let _adoption = adoption_lock.lock().unwrap();
    if store.begin_write(session_id).expect("begin write") == super::WriteOpen::Adopting {
        store.commit_adoption(session_id).expect("commit adoption");
    }
    let resume = resume.elapsed();

    println!(
        "session_append_timing: {last_seq} events, {} KiB log, total {total:?} \
         ({:?}/append); last 1000 appends mean {tail_mean:?} p50 {tail_p50:?} \
         p99 {tail_p99:?}; fork at tip {fork:?}; revert to half {revert:?} \
         (reading and scanning the file alone {scan:?}); cold get {cold_get:?}; \
         resume (begin_write) {resume:?}",
        log_bytes / 1024,
        total / u32::try_from(last_seq).expect("event count"),
    );
}

/// A `metadata` cache without `last_activity` still reads, taking the time
/// from the log's modification time; a complete one reads as written.
#[test]
fn metadata_cache_without_last_activity_reads_the_log_mtime() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).unwrap();
    let session_id = persist_test_session(&store);
    let dir = store.session_dir(session_id);
    let written = read_test_meta_cache(&store, session_id);
    assert_eq!(written, store.get(session_id).unwrap().meta);

    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(meta_path(&dir)).expect("read metadata")).unwrap();
    value
        .as_object_mut()
        .expect("metadata object")
        .remove("last_activity");
    fs::write(meta_path(&dir), serde_json::to_vec(&value).unwrap()).expect("write metadata");
    let modified = fs::metadata(dir.join(EVENTS_FILE))
        .and_then(|metadata| metadata.modified())
        .expect("log mtime");
    let repaired = read_test_meta_cache(&store, session_id);
    assert_eq!(
        repaired.last_activity,
        jiff::Timestamp::try_from(modified).expect("timestamp")
    );
    assert_eq!(repaired.session_id, written.session_id);
}

/// A `metadata` cache that does not decode is rebuilt from the session's log,
/// so the session stays listed, and a child with one is still adopted from
/// the tree directory.
#[test]
fn an_unreadable_metadata_cache_is_rebuilt_from_the_log() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let root_meta = owner.summary(root).expect("root summary").meta;
    let child_meta = owner.summary(child).expect("child summary").meta;
    let root_dir = owner.session_dir(root);
    let child_dir = root_dir.join(SUBAGENTS_DIR).join(child.to_string());
    drop(owner);
    fs::write(meta_path(&root_dir), b"{\"not\": \"metadata\"").expect("corrupt root cache");
    fs::write(meta_path(&child_dir), b"[]").expect("corrupt child cache");
    fs::remove_file(root_dir.join(SUBAGENTS_DIR).join(SUBAGENT_INDEX_FILE))
        .expect("remove the child index");

    let store = SessionStore::open(&data, &cwd).expect("store");
    let listed = store
        .list_roots()
        .into_iter()
        .find(|meta| meta.session_id == root)
        .expect("the root is still listed");
    assert_eq!(listed, root_meta);
    let children = store.children(root).expect("children");
    assert_eq!(
        children
            .iter()
            .map(|child| child.session_id)
            .collect::<Vec<_>>(),
        vec![child]
    );
    assert_eq!(children[0].title, child_meta.title);
}

/// Rewrites a log as the test-only history format 0 holds it: format 0 on
/// `session_created`, and each diagnostic's `message` as `text`. Returns the
/// bytes written.
fn rewrite_as_format_zero(path: &Path) -> Vec<u8> {
    let lines = fs::read_to_string(path)
        .expect("read log")
        .lines()
        .map(|line| {
            let mut value = serde_json::from_str::<serde_json::Value>(line).expect("line");
            if value["payload"]["type"] == "session_created" {
                value["payload"]["history_format"] = serde_json::json!(0);
            }
            if value["payload"]["type"] == "diagnostic" {
                let payload = value["payload"].as_object_mut().expect("payload");
                let message = payload.remove("message").expect("message");
                payload.insert("text".into(), message);
            }
            serde_json::to_string(&value).expect("line") + "\n"
        })
        .collect::<String>()
        .into_bytes();
    fs::write(path, &lines).expect("write format 0");
    lines
}

/// A published root and child, each with a diagnostic, rewritten as
/// history format 0.
struct FormatZeroTree {
    _temporary: tempfile::TempDir,
    data: std::path::PathBuf,
    cwd: std::path::PathBuf,
    root: SessionId,
    child: SessionId,
    root_dir: std::path::PathBuf,
    child_dir: std::path::PathBuf,
    /// The bytes of the root's and the child's format-0 logs.
    originals: [Vec<u8>; 2],
}

fn format_zero_tree() -> FormatZeroTree {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    for session in [root, child] {
        owner
            .append(
                session,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::Diagnostic {
                    source: cookie_agent_protocol::DiagnosticSource::engine("test").unwrap(),
                    kind: cookie_agent_protocol::DiagnosticKind::new("converted").unwrap(),
                    message: format!("note of {session}"),
                    count: None,
                    detail: None,
                },
            )
            .expect("diagnostic");
    }
    let root_dir = owner.session_dir(root);
    let child_dir = root_dir.join(SUBAGENTS_DIR).join(child.to_string());
    drop(owner);
    super::convert::strip_artifact_ownership_for_test(&root_dir)
        .expect("strip ownership sidecars from the legacy fixture");
    let originals = [
        rewrite_as_format_zero(&root_dir.join(EVENTS_FILE)),
        rewrite_as_format_zero(&child_dir.join(EVENTS_FILE)),
    ];
    FormatZeroTree {
        _temporary: temporary,
        data,
        cwd,
        root,
        child,
        root_dir,
        child_dir,
        originals,
    }
}

/// The message of the one diagnostic in `log`.
fn diagnostic_message(log: &crate::events::EventLog) -> String {
    log.event_snapshot()
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::Diagnostic { message, .. } => Some(message.clone()),
            _ => None,
        })
        .expect("diagnostic")
}

fn staged_files(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("read session dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        // The persistent ownership conversion intent is not a staged log.
        .filter(|name| name.ends_with(".convert.tmp") || name.ends_with(".bak"))
        .collect()
}

#[test]
fn a_read_only_open_converts_an_older_history_format_in_memory() {
    let tree = format_zero_tree();
    let log = crate::events::EventLog::open_read_only(tree.root_dir.join(EVENTS_FILE), tree.root)
        .expect("a format-0 log opens read-only");
    assert_eq!(diagnostic_message(&log), format!("note of {}", tree.root));
    assert!(matches!(
        &log.event_snapshot()[0].payload,
        EventPayload::SessionCreated {
            history_format: cookie_agent_protocol::CONVERTED_HISTORY_FORMAT,
            ..
        }
    ));
    assert_eq!(
        fs::read(tree.root_dir.join(EVENTS_FILE)).expect("log"),
        tree.originals[0],
        "nothing is written"
    );
    assert!(staged_files(&tree.root_dir).is_empty());
    // Its writer has to convert the file first.
    let authority = crate::ownership::WriteAuthority::new();
    assert!(
        crate::events::EventLog::open_owned(
            tree.root_dir.join(EVENTS_FILE),
            tree.root,
            authority.capability()
        )
        .is_err()
    );
}

#[test]
fn taking_a_tree_converts_every_log_in_it_and_keeps_the_originals() {
    let tree = format_zero_tree();
    let store = SessionStore::open(&tree.data, &tree.cwd).expect("store");
    let projection = store.open_for_write(tree.root).expect("adopt the root");
    assert_eq!(
        diagnostic_message(&projection.log),
        format!("note of {}", tree.root)
    );
    for (dir, session, original) in [
        (&tree.root_dir, tree.root, &tree.originals[0]),
        (&tree.child_dir, tree.child, &tree.originals[1]),
    ] {
        assert_eq!(
            fs::read(dir.join(format!("{EVENTS_FILE}.v0.bak"))).expect("backup"),
            *original,
            "the original is kept"
        );
        let diagnostic = fs::read_to_string(dir.join(EVENTS_FILE))
            .expect("converted log")
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("line"))
            .find(|line| line["payload"]["type"] == "diagnostic")
            .expect("converted diagnostic");
        assert_eq!(
            diagnostic["payload"]["message"],
            serde_json::json!(format!("note of {session}"))
        );
        assert!(diagnostic["payload"].get("text").is_none());
        let meta: cookie_agent_protocol::SessionMeta =
            serde_json::from_slice(&fs::read(meta_path(dir)).expect("metadata")).expect("decodes");
        assert_eq!(meta.session_id, session);
        assert!(
            staged_files(dir)
                .iter()
                .all(|name| name == &format!("{EVENTS_FILE}.v0.bak")),
            "{:?}",
            staged_files(dir)
        );
    }
    let child = store.get(tree.child).expect("the converted child");
    assert_eq!(
        diagnostic_message(&child.log),
        format!("note of {}", tree.child)
    );
}

#[test]
fn a_failed_conversion_leaves_every_original_untouched() {
    let tree = format_zero_tree();
    // The child's log tells the test converter to fail, after the root's
    // log was already converted beside it.
    let mut lines = String::from_utf8(tree.originals[1].clone()).expect("child log");
    lines.push_str(&format!(
        "{}\n",
        serde_json::json!({"convert_fails": true, "seq": 99, "session_id": tree.child,
            "run_id": null, "timestamp": jiff::Timestamp::now(),
            "payload": {"type": "session_title_committed"}})
    ));
    fs::write(tree.child_dir.join(EVENTS_FILE), &lines).expect("write failing child");
    let index = tree.root_dir.join(SUBAGENTS_DIR).join(SUBAGENT_INDEX_FILE);
    let index_before = fs::read(&index).ok();

    let error = super::convert::convert_tree(tree.root, &tree.root_dir)
        .expect_err("the child's conversion fails");
    assert!(error.to_string().contains("told to fail"), "{error}");
    assert_eq!(
        fs::read(tree.root_dir.join(EVENTS_FILE)).expect("root log"),
        tree.originals[0]
    );
    assert_eq!(
        fs::read(tree.child_dir.join(EVENTS_FILE)).expect("child log"),
        lines.into_bytes()
    );
    assert!(
        staged_files(&tree.root_dir).is_empty(),
        "{:?}",
        staged_files(&tree.root_dir)
    );
    assert!(staged_files(&tree.child_dir).is_empty());
    assert_eq!(fs::read(&index).ok(), index_before);
}

#[test]
fn upgrading_sessions_converts_each_tree_up_front_once() {
    let tree = format_zero_tree();
    let upgrades = super::upgrade_sessions(&tree.data).expect("upgrade");
    assert_eq!(upgrades.len(), 1);
    let (_, root, super::TreeUpgrade::Converted(conversion)) = &upgrades[0] else {
        panic!("{upgrades:?}");
    };
    assert_eq!(*root, tree.root);
    let mut converted = conversion.converted.clone();
    converted.sort_by_key(|(id, _)| id.to_string());
    let mut expected = vec![(tree.root, 0), (tree.child, 0)];
    expected.sort_by_key(|(id, _)| id.to_string());
    assert_eq!(converted, expected);

    let again = super::upgrade_sessions(&tree.data).expect("upgrade again");
    assert!(
        matches!(again.as_slice(), [(_, _, super::TreeUpgrade::Current)]),
        "{again:?}"
    );

    // A tree another process holds is left to it.
    let held = SessionStore::open(&tree.data, &tree.cwd).expect("store");
    held.open_for_write(tree.root).expect("hold the tree");
    let in_use = super::upgrade_sessions(&tree.data).expect("upgrade while held");
    assert!(
        matches!(in_use.as_slice(), [(_, _, super::TreeUpgrade::InUse)]),
        "{in_use:?}"
    );
}

#[test]
fn upgrading_reports_a_log_written_before_history_formats() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let root_dir = owner.session_dir(root);
    let log = root_dir.join(EVENTS_FILE);
    drop(owner);
    super::convert::strip_artifact_ownership_for_test(&root_dir)
        .expect("strip ownership sidecars from the legacy fixture");
    let mut lines = fs::read_to_string(&log)
        .expect("log")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("line"))
        .collect::<Vec<_>>();
    lines[0]["payload"]
        .as_object_mut()
        .expect("payload")
        .remove("history_format");
    let before = lines
        .iter()
        .map(|line| serde_json::to_string(line).expect("line") + "\n")
        .collect::<String>();
    fs::write(&log, &before).expect("write a pre-format log");

    let upgrades = super::upgrade_sessions(&data).expect("upgrade");
    let [(_, _, super::TreeUpgrade::Converted(conversion))] = upgrades.as_slice() else {
        panic!("{upgrades:?}");
    };
    assert!(conversion.converted.is_empty());
    assert_eq!(conversion.left, vec![(root, None)]);
    assert_eq!(fs::read_to_string(&log).expect("log"), before);
}

/// A history page comes from the session's own log: it reads no subagent's
/// log and does not complete the tree, and the final page is left to the
/// path that registers the live tail.
#[test]
fn a_history_page_reads_only_the_session_log() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let store = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&store);
    let child = persist_test_session_with_origin(&store, delegated_origin(root, root, 1));
    append_title(&store, root, "first");
    append_title(&store, root, "second");
    drop(store);

    let observer = SessionStore::open(&data, &cwd).expect("cold observer store");
    let one = std::num::NonZeroU32::new(1);
    let page = observer
        .history_page(root, None, None, one)
        .expect("a page")
        .expect("a history page");
    assert_eq!(page.events.len(), 1);
    assert!(page.has_more);
    assert_eq!(observer.log_open_count(child), 0, "no subagent log read");
    assert!(!observer.is_tree_loaded(root));

    let last = observer
        .history_page(root, None, None, None)
        .expect("an unlimited request");
    assert!(last.is_none(), "an unlimited request is the final page");
    let tip = observer
        .snapshot_events(root, None, None, None)
        .expect("the whole log")
        .events
        .len() as u64;
    let last = observer
        .history_page(root, Some(tip - 1), None, one)
        .expect("the last page");
    assert!(last.is_none(), "the page reaching the tip is the final one");
}

mod archive;
mod artifact_ownership;
mod child_recovery;
mod layout;
mod meta;
mod restart_wait;
mod reviewer;
mod settings;
mod state_file;
mod view;

/// A cold reopen parses and folds its log before it takes any store lock,
/// so another session appends, and a structural change goes ahead, while
/// it parses (store locks and durability, section 4.4).
#[test]
fn a_cold_reopen_parses_before_it_takes_a_store_lock() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let cold = persist_test_session(&store);
    let other = persist_test_session(&store);
    let other_attempt = start_test_attempt(&store, other);
    assert!(store.evict(cold).expect("evict"));
    let (parsed, parsed_receiver) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel::<()>();
    let release_receiver = Mutex::new(release_receiver);
    let hook_store = Arc::downgrade(&store);
    store.install_reopen_parsed_hook_for_test(move |id| {
        let store = hook_store.upgrade().expect("store alive");
        parsed
            .send((id, store.mutation_lock_is_free_for_test()))
            .expect("report the parse");
        release_receiver
            .lock()
            .expect("release lock")
            .recv()
            .expect("released");
    });
    let reopen_store = Arc::clone(&store);
    let reopening = thread::spawn(move || reopen_store.begin_write(cold));
    let (id, free) = parsed_receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the reopen parsed");
    assert_eq!(id, cold);
    assert!(free, "no store lock is held while the log is parsed");
    assert!(!store.is_resident(cold));

    // Another session appends, and is evicted, meanwhile.
    let appended = append_test_in_run_record(&store, other, &other_attempt);
    assert_eq!(store.get(other).unwrap().meta.last_event_seq, appended.seq);
    assert!(store.evict(other).expect("evict another session"));

    release.send(()).expect("release the reopen");
    assert_eq!(
        reopening
            .join()
            .expect("reopen thread")
            .expect("begin write"),
        super::WriteOpen::AlreadyOwned
    );
    assert!(store.is_resident(cold));
}

/// A command to a session this process owns and holds in memory opens it
/// for writing without the exclusive lock (store locks and durability,
/// section 4.4), so a structural change that holds the lock, or waits for a
/// slow write, does not hold every command in the daemon back with it.
#[test]
fn an_owned_resident_session_opens_for_writing_without_the_exclusive_lock() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let resident = persist_test_session(&store);
    let (held, held_receiver) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel::<()>();
    let holder_store = Arc::clone(&store);
    let holding = thread::spawn(move || {
        holder_store.with_mutation_held_for_test(|| {
            held.send(()).expect("report the hold");
            release_receiver.recv().expect("released");
        });
    });
    held_receiver.recv().expect("the lock is held");
    let (opened, opened_receiver) = mpsc::channel();
    let open_store = Arc::clone(&store);
    let opening = thread::spawn(move || {
        opened
            .send(open_store.begin_write(resident))
            .expect("report the open");
    });
    let open = opened_receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the open did not wait for the exclusive lock");
    assert_eq!(open.expect("begin write"), super::WriteOpen::AlreadyOwned);
    release.send(()).expect("release the lock");
    holding.join().expect("holder thread");
    opening.join().expect("open thread");
}

/// Evicting a session closes its log, which syncs what no commit point
/// covered; that sync runs after the exclusive lock, so other sessions
/// append, and commands open sessions, while it takes its time.
#[test]
fn an_evictions_closing_sync_holds_no_store_lock() {
    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let store = SessionStore::open(&temporary.path().join("data"), &cwd).expect("store");
    let evicted = persist_test_session(&store);
    let other = persist_test_session(&store);
    let attempt = start_test_attempt(&store, evicted);
    let other_attempt = start_test_attempt(&store, other);
    // A record that rides along, so closing the log has a sync to run.
    append_test_in_run_record(&store, evicted, &attempt);
    let (closing, release_close) = {
        let log = store.get(evicted).expect("projection").log.clone();
        log.install_sync_hook_for_test()
    };
    let evict_store = Arc::clone(&store);
    let evicting = thread::spawn(move || evict_store.evict(evicted));
    closing
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the closing sync started");
    assert!(
        store.mutation_lock_is_free_for_test(),
        "no store lock is held while the closing log syncs"
    );
    let appended = append_test_in_run_record(&store, other, &other_attempt);
    assert_eq!(store.get(other).unwrap().meta.last_event_seq, appended.seq);
    release_close.send(()).expect("release the closing sync");
    assert!(evicting.join().expect("evict thread").expect("evict"));
    assert!(!store.is_resident(evicted));
}

/// History format 2's conversion of a whole tree: the artifacts move from
/// `artifacts/` to `blobs/`, the large values of every log (here the ACP
/// command lists of the root and its child, the same list stored once) move
/// to blobs written and synced before the logs, and every log reads back
/// whole.
#[test]
fn converting_a_format_one_tree_moves_its_artifacts_and_large_values_to_blobs() {
    use crate::events::blobs::{self, BLOBS_DIR, LEGACY_ARTIFACTS_DIR};

    let temporary = private_tempdir();
    let cwd = temporary.path().join("workspace");
    create_private_test_dir_all(&cwd);
    let data = temporary.path().join("data");
    let owner = SessionStore::open(&data, &cwd).expect("owner store");
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let commands = (0..20)
        .map(|index| cookie_agent_protocol::AcpCommand {
            name: format!("command-{index}"),
            description: "a command the agent offers".into(),
            input_hint: None,
        })
        .collect::<Vec<_>>();
    for session in [root, child] {
        owner
            .append(
                session,
                None,
                cookie_agent_protocol::EventOrigin::new("engine:test").unwrap(),
                EventPayload::AcpSessionUpdated {
                    update: cookie_agent_protocol::AcpSessionUpdate {
                        commands: Some(commands.clone()),
                        ..Default::default()
                    },
                },
            )
            .expect("commands");
    }
    let root_dir = owner.session_dir(root);
    let child_dir = root_dir.join(SUBAGENTS_DIR).join(child.to_string());
    drop(owner);

    // The same tree as history format 1 wrote it: whole values, and the
    // artifacts in `artifacts/`.
    super::convert::strip_artifact_ownership_for_test(&root_dir)
        .expect("strip ownership sidecars from the legacy fixture");
    let blob_dir = root_dir.join(BLOBS_DIR);
    for dir in [&root_dir, &child_dir] {
        let path = dir.join(EVENTS_FILE);
        let lines = fs::read_to_string(&path)
            .expect("read log")
            .lines()
            .map(|line| {
                let mut value = serde_json::from_str::<serde_json::Value>(line).expect("line");
                blobs::internalize(&mut value["payload"], &mut |digest| {
                    blobs::read(&blob_dir, digest)
                })
                .expect("whole");
                if value["payload"]["type"] == "session_created" {
                    value["payload"]["history_format"] = serde_json::json!(1);
                }
                serde_json::to_string(&value).expect("line") + "\n"
            })
            .collect::<String>();
        fs::write(&path, lines).expect("write format 1");
    }
    fs::remove_dir_all(&blob_dir).expect("no blobs in format 1");
    let artifact = b"an artifact of format 1".to_vec();
    let artifact_digest = blobs::digest(&artifact);
    fs::create_dir(root_dir.join(LEGACY_ARTIFACTS_DIR)).expect("artifacts");
    fs::write(
        root_dir.join(LEGACY_ARTIFACTS_DIR).join(&artifact_digest),
        &artifact,
    )
    .expect("an artifact");

    // A read-only open reads it in memory and writes nothing.
    let log = crate::events::EventLog::open_read_only(root_dir.join(EVENTS_FILE), root)
        .expect("a format-1 log opens read-only");
    assert!(log.event_snapshot().iter().any(|event| matches!(
        &event.payload,
        EventPayload::AcpSessionUpdated { update } if update.commands.as_ref() == Some(&commands)
    )));
    assert!(!blob_dir.exists());

    let conversion = super::convert::convert_tree(root, &root_dir).expect("convert");
    assert!(conversion.artifacts_moved);
    assert_eq!(conversion.converted.len(), 2);
    assert!(!root_dir.join(LEGACY_ARTIFACTS_DIR).exists());
    assert_eq!(
        fs::read(blob_dir.join(&artifact_digest)).expect("the artifact"),
        artifact
    );
    let list = serde_json::to_vec(&serde_json::to_value(&commands).unwrap()).unwrap();
    assert_eq!(
        fs::read(blob_dir.join(blobs::digest(&list))).expect("the list's blob"),
        list
    );
    for (dir, session) in [(&root_dir, root), (&child_dir, child)] {
        assert!(dir.join(format!("{EVENTS_FILE}.v1.bak")).is_file());
        let stored = fs::read_to_string(dir.join(EVENTS_FILE)).expect("converted log");
        assert!(stored.contains("\"commands_blob\":\"artifact://sha256/"));
        let log = crate::events::EventLog::open_read_only(dir.join(EVENTS_FILE), session)
            .expect("the converted log opens");
        assert!(log.diagnostics().is_empty(), "{:?}", log.diagnostics());
        assert!(log.event_snapshot().iter().any(|event| matches!(
            &event.payload,
            EventPayload::AcpSessionUpdated { update }
                if update.commands.as_ref() == Some(&commands)
        )));
    }
    // A second conversion finds nothing left to do.
    assert_eq!(
        super::convert::convert_tree(root, &root_dir).expect("again"),
        super::convert::TreeConversion::default()
    );
}
