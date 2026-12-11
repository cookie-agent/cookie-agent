use std::{fs, sync::mpsc, thread, time::Duration};

use cookie_agent_protocol::Usage;
use jiff::SignedDuration;

use super::*;
use crate::usage::dashboard::Price;

fn time(value: &str) -> Timestamp {
    value.parse().unwrap()
}

fn started() -> Timestamp {
    time("2026-01-01T00:00:00Z")
}

fn day(offset: i64) -> Timestamp {
    started() + SignedDuration::from_hours(24 * offset)
}

fn dimensions(project: Option<&str>, agent: &str, model: Option<&str>) -> Dimensions {
    Dimensions {
        project: project.map(|id| ProjectId::new(id).unwrap()),
        agent: AgentId::new(agent).unwrap(),
        model: model.map(|key| key.parse().unwrap()),
    }
}

fn key() -> Dimensions {
    dimensions(None, "worker", None)
}

fn record(store: &DashboardStore, now: Timestamp) {
    store.record(now, key(), &Observation::default());
}

#[test]
fn groups_by_utc_day_and_every_typed_dimension() {
    let store = DashboardStore::memory(started());
    let project = Some("0199a1b2-c3d4");
    let model = Some("provider/fast-model");
    let original = dimensions(project, "worker", model);
    let first = time("2026-01-02T01:59:59-02:00");
    // Same local date, but the offset puts this completion on the previous UTC day.
    let previous = time("2026-01-02T01:59:59+02:00");
    for dims in [
        original.clone(),
        original.clone(),
        dimensions(None, "worker", model),
        dimensions(Some("0199a1b2-aabb"), "worker", model),
        dimensions(project, "helper", model),
        dimensions(project, "worker", Some("other/fast-model")),
        dimensions(project, "worker", None),
    ] {
        store.record(first, dims, &Observation::default());
    }
    store.record(previous, original.clone(), &Observation::default());
    let rows = store.rows(first);
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[0].day, utc_day(day(0)));
    assert_eq!(rows[0].dimensions, original);
    assert_eq!(rows[0].totals.completions, 1);
    for row in &rows[1..] {
        assert_eq!(row.day, utc_day(day(1)));
        assert_eq!(
            row.totals.completions,
            if row.dimensions == original { 2 } else { 1 }
        );
    }
    assert_eq!(store.rows(previous).len(), 1, "future rows are not shown");
}

#[test]
fn restarts_from_only_the_checkpoint_and_keeps_exact_arithmetic() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("usage.json");
    let orphan = root.path().join(".usage.json.interrupted.tmp");
    fs::write(&orphan, b"not a snapshot").unwrap();
    let session = root.path().join("sessions").join("fixture");
    fs::create_dir_all(&session).unwrap();
    fs::write(session.join("events.jsonl"), b"not a session log").unwrap();
    let store = DashboardStore::open(root.path(), started()).unwrap();
    assert!(store.rows(started()).is_empty());
    for amount in [u64::MAX, 7] {
        let usage = Usage {
            input_tokens: Some(amount),
            input_tokens_cache_read: Some(amount),
            ..Usage::default()
        };
        store.record(
            day(1),
            key(),
            &Observation {
                usage,
                price: Some(Price::Estimated(amount)),
            },
        );
    }
    assert!(store.snapshot(day(2)).unwrap());
    let saved = store.view(day(2));
    assert_eq!(saved.collection_started_at, started());
    assert_eq!(saved.checkpointed_at, Some(day(2)));
    assert_eq!(saved.rows.len(), 1);
    let totals = saved.rows[0].totals;
    let exact = u128::from(u64::MAX) + 7;
    assert_eq!(totals.tokens.known_total(), Some(exact));
    assert_eq!(totals.cost.complete_pico_usd(), Some(exact));
    assert_eq!(totals.cache.read_tokens, exact);
    assert_eq!(totals.completions, 2);
    let bytes = fs::read(&path).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["rows"].as_array().unwrap().len(), 1);

    record(&store, day(3)); // No successful checkpoint contains this completion.
    drop(store);
    let restored = DashboardStore::open(root.path(), day(4)).unwrap();
    assert_eq!(restored.view(day(4)), saved);
    assert!(!restored.snapshot(day(4)).unwrap());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(orphan).unwrap(), b"not a snapshot");
}

#[test]
fn preserves_the_thirty_day_window_during_recording_and_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let store = DashboardStore::open(root.path(), started()).unwrap();
    for offset in 0..34 {
        record(&store, day(offset));
    }
    record(&store, day(3)); // Arrived after the retention horizon passed this date.
    record(&store, day(4)); // Still retained and can contribute.
    let rows = store.rows(day(33));
    assert_eq!(rows.len(), 30);
    assert_eq!(rows[0].day, utc_day(day(4)));
    assert_eq!(rows[0].totals.completions, 2);
    assert_eq!(rows[29].day, utc_day(day(33)));
    assert!(store.snapshot(day(33)).unwrap());
    drop(store);

    let restored = DashboardStore::open(root.path(), day(35)).unwrap();
    let view = restored.view(day(35));
    assert_eq!(view.rows, rows[2..]);
    assert_eq!(view.collection_started_at, started());
    assert_eq!(view.checkpointed_at, Some(day(33)));
    assert!(
        restored.snapshot(day(35)).unwrap(),
        "startup pruning is dirty"
    );
    assert!(!restored.snapshot(day(35)).unwrap());
    assert!(restored.snapshot(day(63)).unwrap(), "idle expiry is dirty");
    drop(restored);

    let empty = DashboardStore::open(root.path(), day(64)).unwrap();
    assert!(empty.rows(day(64)).is_empty());
    assert_eq!(empty.view(day(64)).collection_started_at, started());
    assert_eq!(empty.view(day(64)).checkpointed_at, Some(day(63)));
    assert!(!empty.snapshot(day(64)).unwrap());
}

#[test]
fn disabled_store_does_not_load_write_or_lock() {
    let root = tempfile::tempdir().unwrap();
    let disk = DashboardStore::open(root.path(), started()).unwrap();
    record(&disk, started());
    assert!(disk.snapshot(started()).unwrap());
    let saved = fs::read(root.path().join("usage.json")).unwrap();
    let memory = DashboardStore::memory(day(1));
    assert!(memory.rows(day(1)).is_empty());
    record(&memory, day(1));
    let view = memory.view(day(1));
    assert_eq!(view.rows.len(), 1);
    assert_eq!(view.collection_started_at, day(1));
    assert_eq!(view.checkpointed_at, None);
    assert!(!memory.snapshot(day(1)).unwrap());
    assert!(
        memory.rows(day(31)).is_empty(),
        "the memory-only store also ages out"
    );
    assert!(
        memory.rows(day(1)).is_empty(),
        "an expired row never comes back"
    );
    assert_eq!(fs::read(root.path().join("usage.json")).unwrap(), saved);
    assert_eq!(disk.rows(day(1))[0].day, utc_day(started()));
}

#[test]
fn only_dirty_state_is_written() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("usage.json");
    let store = DashboardStore::open(root.path(), started()).unwrap();
    assert!(!store.snapshot(day(1)).unwrap());
    assert!(!path.exists());
    record(&store, day(1));
    assert!(store.snapshot(day(1)).unwrap());
    let original = fs::read(&path).unwrap();
    assert!(!store.snapshot(day(2)).unwrap());
    assert_eq!(fs::read(path).unwrap(), original);
    assert_eq!(store.view(day(2)).checkpointed_at, Some(day(1)));
}

#[test]
fn refusing_invalid_snapshots_preserves_them_and_releases_ownership() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("usage.json");
    let store = DashboardStore::open(root.path(), started()).unwrap();
    record(&store, started());
    assert!(store.snapshot(started()).unwrap());
    drop(store);
    let valid = fs::read(&path).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    let mut wrong_version = parsed.clone();
    wrong_version["version"] = 9.into();
    let mut duplicate = parsed.clone();
    duplicate["rows"]
        .as_array_mut()
        .unwrap()
        .push(parsed["rows"][0].clone());
    let mut bad_model = parsed.clone();
    bad_model["rows"][0]["dimensions"]["model"] = "missing-separator".into();
    let mut wrong_date = parsed.clone();
    wrong_date["rows"][0]["day"] = "2026-01-02".into();
    let mut bad_totals = parsed.clone();
    bad_totals["rows"][0]["totals"]["token_reports"] = 2.into();
    let invalid_snapshots = [wrong_version, duplicate, bad_model, wrong_date, bad_totals];
    let invalid_snapshots = invalid_snapshots
        .iter()
        .map(|value| serde_json::to_vec(value).unwrap())
        .chain([b"{truncated".to_vec()]);
    for bytes in invalid_snapshots {
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            DashboardStore::open(root.path(), started())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::write(&path, valid).unwrap();
    assert_eq!(
        DashboardStore::open(root.path(), started())
            .unwrap()
            .rows(started())
            .len(),
        1
    );
}

#[test]
fn only_one_writer_can_own_a_root() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let first = DashboardStore::open(root.path(), started()).unwrap();
    assert!(DashboardStore::open(other.path(), started()).is_ok());
    assert_eq!(
        DashboardStore::open(&root.path().join("."), day(1))
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    let fallback = DashboardStore::memory(day(1));
    record(&fallback, day(1));
    assert!(!fallback.snapshot(day(1)).unwrap());
    record(&first, started());
    assert!(first.snapshot(day(1)).unwrap());
    drop(first);
    let second = DashboardStore::open(root.path(), day(2)).unwrap();
    assert_eq!(second.rows(day(2))[0].day, utc_day(started()));
}

#[test]
fn failed_replace_keeps_the_prior_snapshot_and_retries_pending_changes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("usage.json");
    let store = DashboardStore::open(root.path(), started()).unwrap();
    record(&store, started());
    assert!(store.snapshot(started()).unwrap());
    let original = fs::read(&path).unwrap();

    record(&store, started());
    let error = store.save(day(1), |view| {
        store
            .disk
            .as_ref()
            .unwrap()
            .replace_with(view, |staged, target| {
                assert_eq!(target, path);
                assert_ne!(fs::read(staged).unwrap(), original);
                assert_eq!(
                    fs::read(target).unwrap(),
                    original,
                    "previous file intact until rename"
                );
                Err(io::Error::other("injected replacement failure"))
            })
    });
    assert!(error.is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(
        fs::read_dir(root.path()).unwrap().count(),
        2,
        "failed staging file removed"
    );
    assert_eq!(store.view(day(1)).checkpointed_at, Some(started()));
    assert!(store.snapshot(day(2)).unwrap());
    drop(store);
    let restored = DashboardStore::open(root.path(), day(2)).unwrap();
    assert_eq!(restored.rows(day(2))[0].totals.completions, 2);
    assert_eq!(restored.view(day(2)).checkpointed_at, Some(day(2)));
}

#[test]
fn records_and_reads_continue_during_io_and_a_racing_record_stays_dirty() {
    let root = tempfile::tempdir().unwrap();
    let store = DashboardStore::open(root.path(), started()).unwrap();
    record(&store, started());
    thread::scope(|scope| {
        let store = &store;
        let (saving, entered) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let save = scope.spawn(move || {
            store.save(day(1), move |view| {
                assert_eq!(view.rows[0].totals.completions, 1);
                saving.send(()).unwrap();
                wait.recv().unwrap();
                store.disk.as_ref().unwrap().replace(view)
            })
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let (done, recorded) = mpsc::channel();
        let completion = scope.spawn(move || {
            record(store, started());
            done.send(store.view(day(1))).unwrap();
        });
        let view = recorded.recv_timeout(Duration::from_secs(5));
        resume.send(()).unwrap();
        assert_eq!(view.unwrap().rows[0].totals.completions, 2);
        completion.join().unwrap();
        assert!(save.join().unwrap().unwrap());
    });
    assert!(store.snapshot(day(2)).unwrap());
    assert!(!store.snapshot(day(2)).unwrap());
    drop(store);
    let restored = DashboardStore::open(root.path(), day(2)).unwrap();
    assert_eq!(restored.rows(day(2))[0].totals.completions, 2);
}
