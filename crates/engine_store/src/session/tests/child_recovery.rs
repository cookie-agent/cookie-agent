use std::time::Instant;

use cookie_agent_protocol::{
    ClientRunId, ProducerDeliveryMode, ProducerIdempotencyKey, ProducerMessageId, ProducerOwner,
    RunOutcome,
};

use super::{
    EVENTS_FILE, EventPayload, ProductsObserver, RunId, SafeDisplayText, SessionId, SessionStatus,
    SessionStore, TreeLoadProducts, TreeLoadStatus, append_realistic_run, append_title,
    delegated_origin, fs, fuzz_scaffolding, persist_test_session, persist_test_session_with_origin,
    private_tempdir, test_origin, write_private_test_file,
};

const CACHE: &str = "child-recovery.json";

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        Self(private_tempdir())
    }

    fn open(&self) -> std::sync::Arc<SessionStore> {
        SessionStore::open(self.0.path(), self.0.path()).expect("open fixture store")
    }
}

fn full_parses() -> usize {
    crate::events::EVENT_LOG_PARSES.with(std::cell::Cell::get)
}

fn child_recovery_path(store: &SessionStore, child: SessionId) -> std::path::PathBuf {
    store.session_dir(child).join(CACHE)
}

fn end_run(store: &SessionStore, child: SessionId, run: RunId, outcome: RunOutcome) {
    store
        .append(
            child,
            Some(run),
            test_origin(),
            EventPayload::run_finished(outcome),
        )
        .expect("finish child run");
}

fn start_another_run(store: &SessionStore, child: SessionId) -> RunId {
    let (_, _, _, _, mut started) = fuzz_scaffolding(store, child);
    let EventPayload::RunStarted { client_run_id, .. } = &mut started else {
        unreachable!("fixture run start");
    };
    let run = RunId::new_v7();
    *client_run_id = ClientRunId::new(format!("resume-{run}")).expect("test client run id");
    store
        .append(child, Some(run), test_origin(), started)
        .expect("start another run in the child");
    run
}

fn completed_child(store: &SessionStore, root: SessionId, title: &str) -> (SessionId, RunId) {
    let child = persist_test_session_with_origin(store, delegated_origin(root, root, 1));
    let (run, ..) = fuzz_scaffolding(store, child);
    append_title(store, child, title);
    end_run(
        store,
        child,
        run,
        RunOutcome::completed(Some("done".into())),
    );
    (child, run)
}

fn delivered(observer: &ProductsObserver) -> std::sync::Arc<TreeLoadProducts> {
    let deliveries = observer.deliveries.lock().expect("observer deliveries");
    assert_eq!(deliveries.len(), 1, "one completed tree pass");
    deliveries[0].clone()
}

fn assert_same_products(expected: &TreeLoadProducts, actual: &TreeLoadProducts) {
    assert_eq!(actual.root, expected.root);
    assert_eq!(actual.delegations, expected.delegations);
    assert_eq!(actual.grants, expected.grants);
    assert_eq!(actual.producer_sessions, expected.producer_sessions);
    assert_eq!(actual.producer_projections, expected.producer_projections);
    assert_eq!(actual.summaries.len(), expected.summaries.len());
    for summary in &expected.summaries {
        let cached = actual
            .summaries
            .iter()
            .find(|candidate| candidate.meta.session_id == summary.meta.session_id)
            .expect("child in products");
        assert_eq!(cached.meta, summary.meta);
        assert_eq!(cached.usage, summary.usage);
        assert_eq!(cached.usage_rollup, summary.usage_rollup);
    }
    assert_eq!(actual.parent_facts.len(), expected.parent_facts.len());
    for (session, facts) in &expected.parent_facts {
        let cached = &actual.parent_facts[session];
        assert_eq!(cached.root_session_id, facts.root_session_id);
        assert_eq!(cached.delegated, facts.delegated);
        assert_eq!(cached.queued, facts.queued);
        assert_eq!(cached.producer_accepted, facts.producer_accepted);
        assert_eq!(cached.interrupted_runs, facts.interrupted_runs);
    }
}

/// A disposable timing probe as well as a regression test. Gate on log opens
/// and full parses, never on timings (the filesystem cache may be warm).
#[test]
fn settled_native_children_backfill_once_and_skip_cold_log_parses() {
    const CHILDREN: usize = 4;
    const TURNS: usize = 32;
    super::super::skip_reference_fold();
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let mut children = Vec::new();
    for index in 0..CHILDREN {
        let (parent, depth) = if index == 1 {
            (children[0], 2)
        } else {
            (root, 1)
        };
        let child = persist_test_session_with_origin(&owner, delegated_origin(root, parent, depth));
        children.push(child);
    }
    let mut logs = Vec::new();
    for &child in &children {
        let (run, model, agent, fingerprint, _) = fuzz_scaffolding(&owner, child);
        append_realistic_run(
            &owner,
            child,
            run,
            None,
            &model,
            &agent,
            &fingerprint,
            1,
            TURNS,
            None,
            |_, _| {},
        );
        let projection = owner.get(child).expect("settled child");
        assert_eq!(projection.log.window_for_test(), None, "no log compaction");
        assert_eq!(projection.usage_rollup.request_count, TURNS as u64);
        let cache = child_recovery_path(&owner, child);
        let bytes = fs::metadata(owner.session_dir(child).join(EVENTS_FILE))
            .expect("fixture log")
            .len();
        logs.push((child, run, cache, bytes));
    }
    // Give the nested parent a nonempty interrupted-run fact to round-trip.
    let parent = children[0];
    let interrupted = start_another_run(&owner, parent);
    end_run(
        &owner,
        parent,
        interrupted,
        RunOutcome::Interrupted { reason: None },
    );
    assert!(
        child_recovery_path(&owner, parent).is_file(),
        "terminal append writes the cache"
    );
    assert!(!child_recovery_path(&owner, root).exists());
    drop(owner);

    // Simulate logs written before this cache existed, regardless of when the
    // current writer generated it.
    for (_, _, cache, _) in &logs {
        if cache.exists() {
            fs::remove_file(cache).expect("remove derived fixture cache");
        }
    }
    let uncached = fixture.open();
    let log_observer = std::sync::Arc::new(ProductsObserver::default());
    uncached
        .set_tree_load_observer(log_observer.clone())
        .expect("record uncached products");
    for &(child, _, _, _) in &logs {
        assert_eq!(uncached.log_open_count(child), 0, "startup is lazy");
    }
    let before = full_parses();
    let start = Instant::now();
    uncached.load_tree(root).expect("load legacy tree");
    let uncached_elapsed = start.elapsed();
    let uncached_parses = full_parses() - before;
    assert_eq!(uncached_parses, CHILDREN + 1);
    assert_eq!(uncached.log_open_count(root), 1);
    for (child, run, cache, _) in &logs {
        assert_eq!(uncached.log_open_count(*child), 1, "backfill folds {child}");
        assert!(
            !cache.exists(),
            "read-only recovery cannot backfill {child}"
        );
        assert_eq!(
            uncached.terminal_run_status(*child, *run),
            Some(SessionStatus::Completed)
        );
        assert!(!uncached.is_resident(*child));
    }
    let uncached_products = delivered(&log_observer);
    let uncached_edges = uncached.tree_child_ids(root).expect("uncached tree edges");
    assert_eq!(uncached_edges[&children[0]], vec![children[1]]);

    let before = full_parses();
    let start = Instant::now();
    uncached
        .open_for_write(root)
        .expect("adopt root and backfill");
    let backfill_elapsed = start.elapsed();
    assert_eq!(
        full_parses() - before,
        0,
        "backfill reuses the verified harvest"
    );
    for (child, _, cache, _) in &logs {
        assert_eq!(
            uncached.log_open_count(*child),
            1,
            "backfill did not reopen {child}"
        );
        assert!(cache.is_file(), "backfilled cache for {child}");
        assert!(!uncached.is_resident(*child));
    }
    assert!(!child_recovery_path(&uncached, root).exists());
    drop(uncached);

    let cold = fixture.open();
    let cache_observer = std::sync::Arc::new(ProductsObserver::default());
    cold.set_tree_load_observer(cache_observer.clone())
        .expect("record cached products");
    let before = full_parses();
    let start = Instant::now();
    cold.load_tree(root).expect("cold recovery from summaries");
    let cached_elapsed = start.elapsed();
    let cached_parses = full_parses() - before;
    assert_eq!(cached_parses, 1, "only the root is parsed");
    assert_eq!(cold.log_open_count(root), 1);
    let cached_products = delivered(&cache_observer);
    assert_same_products(&uncached_products, &cached_products);
    let facts = &cached_products.parent_facts[&parent];
    assert!(facts.delegated);
    assert_eq!(facts.root_session_id, root);
    assert_eq!(facts.interrupted_runs, vec![interrupted]);
    assert_eq!(
        cold.terminal_run_status(parent, interrupted),
        Some(SessionStatus::Interrupted)
    );
    assert_eq!(
        cold.tree_child_ids(root).expect("cached tree edges"),
        uncached_edges
    );
    for (child, run, _, _) in &logs {
        assert_eq!(
            cold.terminal_run_status(*child, *run),
            Some(SessionStatus::Completed)
        );
        assert_eq!(
            cold.summary(*child)
                .expect("cached usage")
                .usage_rollup
                .request_count,
            TURNS as u64
        );
        assert_eq!(cold.log_open_count(*child), 0, "cached child {child}");
        assert!(!cold.is_resident(*child));
    }
    let bytes: u64 = logs.iter().map(|(_, _, _, bytes)| bytes).sum();
    eprintln!(
        "child recovery: {CHILDREN} native child logs ({bytes} bytes), \
         {uncached_parses} -> {cached_parses} full parses ({} skipped); \
         uncached {uncached_elapsed:?}, adoption/backfill {backfill_elapsed:?}, cached {cached_elapsed:?}",
        uncached_parses - cached_parses,
    );
}

#[test]
fn invalid_or_missing_child_recovery_caches_fall_back_to_their_own_logs() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let cases = ["valid", "stale", "corrupt", "cross-child", "absent"].map(|label| {
        let (child, run) = completed_child(&owner, root, label);
        (label, child, run, child_recovery_path(&owner, child))
    });
    drop(owner);
    let setup = fixture.open();
    setup.open_for_write(root).expect("fill all fixture caches");
    let [
        (_, _, _, valid_cache),
        (_, stale, _, stale_cache),
        (_, _, _, corrupt_cache),
        (_, _, _, crossed_cache),
        (_, _, _, absent_cache),
    ] = &cases;
    let old = fs::read(stale_cache).expect("old child cache");
    setup.open_for_write(*stale).expect("adopt child");
    append_title(&setup, *stale, "new authoritative title");
    drop(setup);
    fs::write(stale_cache, &old).expect("restore stale summary");
    fs::write(corrupt_cache, b"{not json").expect("corrupt the cache");
    fs::write(
        crossed_cache,
        fs::read(valid_cache).expect("other child's cache"),
    )
    .expect("substitute another child's cache");
    fs::remove_file(absent_cache).expect("remove one child cache");

    let cold = fixture.open();
    let before = full_parses();
    cold.load_tree(root).expect("recover despite bad caches");
    assert_eq!(full_parses() - before, 5, "root and four fallback parses");
    for (label, child, run, _) in cases {
        assert_eq!(
            cold.log_open_count(child),
            usize::from(label != "valid"),
            "{label}"
        );
        let expected_title = if label == "stale" {
            "new authoritative title"
        } else {
            label
        };
        let summary = cold.summary(child).expect("child summary");
        assert_eq!(summary.meta.session_id, child);
        assert_eq!(
            summary.meta.title.as_ref().expect("title").as_str(),
            expected_title
        );
        assert_eq!(
            cold.terminal_run_status(child, run),
            Some(SessionStatus::Completed)
        );
        assert!(!cold.is_resident(child));
    }
}

#[test]
fn browsing_a_child_does_not_write_recovery_caches_even_when_it_reads_the_log() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let (child, _) = completed_child(&owner, root, "browse this child");
    let recovery = child_recovery_path(&owner, child);
    let directory = owner.session_dir(child);
    drop(owner);
    let corrupt = b"{not json";
    if recovery.exists() {
        fs::write(&recovery, corrupt).expect("corrupt the fixture cache");
    } else {
        write_private_test_file(&recovery, corrupt);
    }
    // A malformed metadata file preserves placement, but cannot serve the
    // display snapshot: the read-only browse must actually fold the log.
    let metadata = super::meta_path(&directory);
    let malformed_meta = b"{not metadata";
    fs::write(&metadata, malformed_meta).expect("invalidate display metadata");
    let cold = fixture.open();
    let browsed = cold.browse_tree(child).expect("browse a published child");
    assert_eq!(browsed.session.session_id, child);
    assert_eq!(browsed.session.status, SessionStatus::Completed);
    assert_eq!(cold.log_open_count(child), 1, "browse needed the log");
    assert_eq!(cold.tree_load_status(root), TreeLoadStatus::Unloaded);
    assert!(!cold.is_resident(child));
    assert_eq!(fs::read(&recovery).expect("untouched cache"), corrupt);
    assert_eq!(
        fs::read(&metadata).expect("untouched metadata"),
        malformed_meta
    );
    drop(cold);

    fs::remove_file(&recovery).expect("remove the corrupt fixture cache");
    let cold = fixture.open();
    assert_eq!(
        cold.browse_tree(child)
            .expect("browse without caches")
            .session
            .session_id,
        child
    );
    assert_eq!(cold.log_open_count(child), 1);
    assert_eq!(cold.tree_load_status(root), TreeLoadStatus::Unloaded);
    assert!(
        !recovery.exists(),
        "browsing never backfills recovery state"
    );
    assert_eq!(
        fs::read(&metadata).expect("untouched metadata"),
        malformed_meta
    );
}

#[test]
fn resuming_a_cached_child_uses_its_authoritative_history() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let (child, run) = completed_child(&owner, root, "before resume");
    let expected = owner.get(child).expect("child history").log.events();
    let log_path = owner.session_dir(child).join(EVENTS_FILE);
    let cache_path = child_recovery_path(&owner, child);
    drop(owner);
    let backfill = fixture.open();
    backfill
        .open_for_write(root)
        .expect("adopt root and backfill child");
    drop(backfill);
    assert!(cache_path.is_file());

    let cold = fixture.open();
    cold.load_tree(root)
        .expect("recover tree without child log");
    assert_eq!(cold.log_open_count(child), 0);
    let before = full_parses();
    let resumed = cold.open_for_write(child).expect("resume child");
    assert_eq!(
        full_parses() - before,
        1,
        "resume actually parses child history"
    );
    assert_eq!(resumed.log.events(), expected);
    let run2 = start_another_run(&cold, child);
    append_title(&cold, child, "after resume");
    end_run(
        &cold,
        child,
        run2,
        RunOutcome::completed(Some("resumed run".into())),
    );
    drop(resumed);
    drop(cold);

    let log = crate::events::EventLog::open_read_only(log_path, child).expect("authoritative log");
    let records = log.events();
    assert_eq!(records.len(), expected.len() + 3);
    assert_eq!(&records[..expected.len()], &expected[..]);
    assert_eq!(
        records.last().expect("new run terminal record").run_id,
        Some(run2)
    );
    let reopened = fixture.open();
    reopened
        .load_tree(root)
        .expect("recover resumed child from disk");
    assert_eq!(
        reopened.log_open_count(child),
        0,
        "newly settled cache replaces the old snapshot"
    );
    assert_eq!(
        reopened.terminal_run_status(child, run),
        Some(SessionStatus::Completed)
    );
    assert_eq!(
        reopened.terminal_run_status(child, run2),
        Some(SessionStatus::Completed)
    );
    assert_eq!(
        reopened
            .summary(child)
            .expect("latest summary")
            .meta
            .title
            .as_ref()
            .expect("title")
            .as_str(),
        "after resume"
    );
}

#[test]
fn recovery_keeps_folding_running_children_and_terminal_children_with_pending_producers() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let running = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let (running_run, ..) = fuzz_scaffolding(&owner, running);
    let (child, run) = completed_child(&owner, root, "awaiting delivery");
    // A finished run can still owe producer reconciliation. Mail accepted
    // after it ended must survive recovery even if the run had a valid cache.
    let invocation_id = cookie_agent_protocol::InvocationId::new_v7();
    let message_id = ProducerMessageId::new_v7();
    owner
        .append(
            child,
            None,
            test_origin(),
            EventPayload::ProducerMessageAccepted {
                message_id,
                producer_owner: ProducerOwner::Delegation { invocation_id },
                mode: ProducerDeliveryMode::Queue,
                idempotency_key: ProducerIdempotencyKey::new("test-accepted-delegation")
                    .expect("key"),
                description: SafeDisplayText::new("Delegation delivery").expect("description"),
                body: "pending delivery".into(),
                reminder: None,
                agent_hop: None,
                retained_output: None,
            },
        )
        .expect("child accepts a producer message");
    let running_cache = child_recovery_path(&owner, running);
    let terminal_cache = child_recovery_path(&owner, child);
    drop(owner);
    let old_terminal = fs::read(&terminal_cache).expect("cache from before delivery");

    for _ in 0..2 {
        let cold = fixture.open();
        let observer = std::sync::Arc::new(ProductsObserver::default());
        cold.set_tree_load_observer(observer.clone())
            .expect("record recovered products");
        cold.open_for_write(root)
            .expect("recover and try owned backfill");
        assert_eq!(cold.log_open_count(running), 1);
        assert_eq!(cold.log_open_count(child), 1);
        assert!(!running_cache.exists(), "a running child stays uncached");
        assert_eq!(
            fs::read(&terminal_cache).expect("old cache"),
            old_terminal,
            "no backfill for a terminal child with pending reconciliation"
        );
        assert_eq!(cold.terminal_run_status(running, running_run), None);
        assert_eq!(
            cold.terminal_run_status(child, run),
            Some(SessionStatus::Completed)
        );
        let products = delivered(&observer);
        assert_eq!(products.producer_sessions, vec![child]);
        let [(producer, projection)] = products.producer_projections.as_slice() else {
            panic!("expected the child's pending producer projection");
        };
        assert_eq!(*producer, child);
        assert_eq!(projection.messages[0].message_id, message_id);
        assert!(crate::goal_projection::pending(&projection.messages[0]));
        assert_eq!(
            products.parent_facts[&child].producer_accepted,
            vec![invocation_id]
        );
    }
}

/// Mail waiting in a held child starts nothing before the hold ends, so a load
/// asks nothing of the child and its saved summary stands in for its log. The
/// ACP agent's own work is shown while held, so it still does.
#[test]
fn a_held_childs_waiting_mail_leaves_it_to_its_summary() {
    let cases = [
        (
            ProducerOwner::Agent {
                session_id: SessionId::new_v7(),
            },
            Some(0),
            false,
        ),
        (
            ProducerOwner::AcpAgent {
                agent: cookie_agent_protocol::AgentId::new("claude").expect("agent"),
                sender: None,
            },
            None,
            true,
        ),
    ];
    for (producer_owner, agent_hop, reconciled) in cases {
        let fixture = Fixture::new();
        let owner = fixture.open();
        let root = persist_test_session(&owner);
        let (child, _) = completed_child(&owner, root, "held with mail");
        for event in [
            EventPayload::ProducerMessageAccepted {
                message_id: ProducerMessageId::new_v7(),
                producer_owner,
                mode: ProducerDeliveryMode::Steer,
                idempotency_key: ProducerIdempotencyKey::new("test-held-mail").expect("key"),
                description: SafeDisplayText::new("Mail").expect("description"),
                body: "a note".into(),
                reminder: None,
                agent_hop,
                retained_output: None,
            },
            EventPayload::AutomaticRunsHeld {
                reason: cookie_agent_protocol::Open::Known(
                    cookie_agent_protocol::HeldReason::Failing {
                        failures: 3,
                        error: None,
                    },
                ),
            },
        ] {
            owner
                .append(child, None, test_origin(), event)
                .expect("append to the child");
        }
        drop(owner);
        let cold = fixture.open();
        let observer = std::sync::Arc::new(ProductsObserver::default());
        cold.set_tree_load_observer(observer.clone())
            .expect("record recovered products");
        cold.open_for_write(root).expect("load the tree");
        assert_eq!(cold.log_open_count(child), usize::from(reconciled));
        assert_eq!(
            delivered(&observer).producer_sessions.contains(&child),
            reconciled
        );
        assert!(cold.summary(child).expect("summary").meta.held.is_some());
    }
}

#[test]
fn a_child_with_values_stored_beside_its_log_is_served_by_its_summary() {
    use crate::events::{EventLog, blobs};

    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let (run, model, agent, fingerprint, _) = fuzz_scaffolding(&owner, child);
    let output = "externalized output\n".repeat(blobs::OUTPUT_BLOB_MIN_BYTES / 10);
    append_realistic_run(
        &owner,
        child,
        run,
        None,
        &model,
        &agent,
        &fingerprint,
        1,
        1,
        Some(&output),
        |_, _| {},
    );
    append_title(&owner, child, "child with externalized output");
    let log_path = owner.session_dir(child).join(EVENTS_FILE);
    let recovery = child_recovery_path(&owner, child);
    drop(owner);
    assert!(
        !log_path
            .with_file_name(crate::events::state_file::STATE_FILE)
            .exists(),
        "a small child does not need a state file to be cacheable"
    );
    let digest = blobs::digest(output.as_bytes());
    let blob_path = blobs::tree_blob_dir(&log_path).join(&digest);
    assert_eq!(
        fs::read(&blob_path).expect("externalized result"),
        output.as_bytes()
    );
    let log_bytes = fs::read_to_string(&log_path).expect("child log");
    assert!(log_bytes.contains(&format!("\"output_blob\":\"artifact://sha256/{digest}\"")));
    let backfill = fixture.open();
    backfill
        .open_for_write(root)
        .expect("backfill child recovery");
    drop(backfill);
    assert!(recovery.is_file());
    let served_by_summary = || {
        let cold = fixture.open();
        cold.load_tree(root).expect("recover from the summary");
        assert_eq!(cold.log_open_count(child), 0);
        let summary = cold.summary(child).expect("cached summary");
        assert_eq!(summary.usage_rollup.request_count, 1);
    };
    served_by_summary();

    // The summary holds none of the value: losing it is the log's to report.
    fs::remove_file(&blob_path).expect("lose the externalized result");
    served_by_summary();
    let log = EventLog::open_read_only(log_path, child).expect("normal reader opens the log");
    assert!(
        log.diagnostics()
            .iter()
            .any(|event| event.skipped && event.reason.contains(&digest))
    );
}

#[test]
fn cached_child_revalidates_same_length_history_replacement_before_install() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let (child, _) = completed_child(&owner, root, "before replace");
    let path = owner.session_dir(child).join(EVENTS_FILE);
    assert!(child_recovery_path(&owner, child).is_file());
    drop(owner);

    // This has no resident tip or length change to distinguish it from the
    // cached log. A newly opened log still sees an ordinary valid title event.
    let raw = fs::read_to_string(&path).expect("original child log");
    let replacement = raw.replace("before replace", "after  replace");
    assert_ne!(replacement, raw);
    assert_eq!(replacement.len(), raw.len());
    let replacement_path = path.with_extension("replacement");
    write_private_test_file(&replacement_path, replacement);

    let cold = fixture.open();
    let passes = Arc::new(AtomicUsize::new(0));
    let observed_passes = passes.clone();
    let store = Arc::downgrade(&cold);
    cold.install_tree_load_read_hook_for_test(move |loaded_root| {
        assert_eq!(loaded_root, root);
        if observed_passes.fetch_add(1, Ordering::Relaxed) == 0 {
            assert_eq!(
                store.upgrade().expect("cold store").log_open_count(child),
                0,
                "the first harvest really used the cache"
            );
            fs::rename(&replacement_path, &path).expect("replace child log before install");
        }
    });
    cold.load_tree(root).expect("retry the raced cache hit");
    assert_eq!(
        passes.load(Ordering::Relaxed),
        2,
        "one rejected harvest and one retry"
    );
    assert_eq!(cold.log_open_count(child), 1, "retry read the child log");
    let summary = cold.summary(child).expect("replacement summary");
    assert_eq!(
        summary.meta.title.as_ref().expect("title").as_str(),
        "after  replace"
    );
}

#[test]
fn delegated_child_that_terminates_before_its_first_run_can_be_cached() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let child = super::create_buffered_child(&owner, root);
    owner
        .persist_buffered_session(child)
        .expect("publish runless child");
    let cache = child_recovery_path(&owner, child);
    assert!(!cache.exists(), "idle child has not settled");
    owner
        .append(
            child,
            None,
            test_origin(),
            EventPayload::DelegateChildTerminated {
                status: SessionStatus::Cancelled,
                reason: None,
            },
        )
        .expect("settle child without a run");
    assert!(cache.is_file(), "runless terminal append writes the cache");
    drop(owner);

    let cold = fixture.open();
    cold.load_tree(root).expect("recover runless child");
    assert_eq!(cold.log_open_count(child), 0);
    assert_eq!(
        cold.summary(child).expect("runless summary").meta.status,
        SessionStatus::Cancelled
    );
    assert!(!cold.is_resident(child));
}

/// An approval its ended run left open waits for nobody, so the child's saved
/// summary still stands in for its log.
#[test]
fn an_approval_an_ended_run_left_open_leaves_the_child_to_its_summary() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
    let (run, ..) = fuzz_scaffolding(&owner, child);
    owner
        .append(
            child,
            Some(run),
            test_origin(),
            EventPayload::ApprovalRequested {
                request: crate::events::tests::approval_request(),
            },
        )
        .expect("ask for approval");
    assert!(!child_recovery_path(&owner, child).exists());
    end_run(&owner, child, run, RunOutcome::Cancelled { reason: None });
    drop(owner);

    let cold = fixture.open();
    cold.open_for_write(root).expect("load the tree");
    assert_eq!(cold.log_open_count(child), 0);
    let log = cold.readable_log(child).expect("child log");
    assert_eq!(log.state().open_approvals().count(), 1);
}

/// A summary holds the child's last answer up to a size; a longer one is read
/// from the log.
#[test]
fn a_childs_last_text_comes_from_its_summary_unless_it_is_long() {
    let fixture = Fixture::new();
    let owner = fixture.open();
    let root = persist_test_session(&owner);
    let texts = [
        ("short answer".to_owned(), 0),
        ("\u{1}\"\\\n".repeat(4 * 1024), 0),
        ("long answer ".repeat(4 * 1024), 1),
    ];
    let children = texts.map(|(text, opens)| {
        let child = persist_test_session_with_origin(&owner, delegated_origin(root, root, 1));
        let (run, ..) = fuzz_scaffolding(&owner, child);
        end_run(
            &owner,
            child,
            run,
            RunOutcome::completed(Some(text.clone())),
        );
        assert!(child_recovery_path(&owner, child).is_file());
        (child, text, opens)
    });
    drop(owner);

    let cold = fixture.open();
    cold.load_tree(root).expect("load the tree");
    for (child, text, opens) in children {
        assert_eq!(cold.last_text(child).expect("last text"), text);
        assert_eq!(cold.log_open_count(child), opens);
    }
}
