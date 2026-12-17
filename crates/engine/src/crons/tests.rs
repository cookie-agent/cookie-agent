use cookie_agent_protocol::{
    AgentId, CronActor, CronAgentActor, CronJobId, CronMaxRuns, ProducerDeliveryMode, SessionId,
};
use jiff::{Timestamp, tz::TimeZone};

use super::{
    CronStore, StoredDisabled, StoredFire, StoredJob, StoredSchedule, StoredSkip, StoredTarget,
    schedule::{CronExpr, parse_delay},
};

fn at(text: &str) -> Timestamp {
    text.parse().expect("timestamp")
}

fn next(expression: &str, after: &str, zone: &TimeZone) -> Timestamp {
    CronExpr::parse(expression)
        .expect("expression")
        .next_after(at(after), zone)
        .expect("a next match")
}

fn utc(expression: &str, after: &str) -> String {
    next(expression, after, &TimeZone::UTC).to_string()
}

fn new_york() -> TimeZone {
    TimeZone::get("America/New_York").expect("the America/New_York zone")
}

#[test]
fn cron_expressions_refuse_what_cannot_be_read() {
    for (expression, reason) in [
        ("0 3 * *", "five fields"),
        ("0 3 * * * *", "five fields"),
        ("60 * * * *", "outside 0-59"),
        ("* 24 * * *", "outside 0-23"),
        ("* * 0 * *", "outside 1-31"),
        ("* * * 13 *", "outside 1-12"),
        ("* * * * 8", "outside 0-7"),
        ("5-1 * * * *", "runs backwards"),
        ("*/0 * * * *", "the step"),
        ("*/x * * * *", "the step"),
        ("a * * * *", "not a valid minute"),
        ("1,,2 * * * *", "not a valid minute"),
        ("0 0 30 2 *", "no next match"),
        ("0 0 31 4,6,9,11 *", "no next match"),
    ] {
        let error = CronExpr::parse(expression).expect_err(expression);
        assert!(error.contains(reason), "{expression}: {error}");
    }
}

#[test]
fn a_restricted_day_of_week_makes_february_30th_reachable() {
    // Vixie OR: the 30th of February never comes, but Mondays in February do.
    assert_eq!(
        utc("0 0 30 2 1", "2026-10-22T00:00:00Z"),
        "2027-02-01T00:00:00Z"
    );
}

#[test]
fn next_matches_cross_hours_days_and_month_ends() {
    assert_eq!(
        utc("0 3 * * *", "2026-10-22T18:00:00Z"),
        "2026-10-23T03:00:00Z"
    );
    // Strictly after: a time that matches is not its own next match.
    assert_eq!(
        utc("0 3 * * *", "2026-10-23T03:00:00Z"),
        "2026-10-24T03:00:00Z"
    );
    assert_eq!(
        utc("0 3 * * *", "2026-10-23T02:59:59Z"),
        "2026-10-23T03:00:00Z"
    );
    assert_eq!(
        utc("*/15 * * * *", "2026-10-22T10:07:30Z"),
        "2026-10-22T10:15:00Z"
    );
    assert_eq!(
        utc("5/20 * * * *", "2026-10-22T10:25:00Z"),
        "2026-10-22T10:45:00Z"
    );
    assert_eq!(
        utc("5/20 * * * *", "2026-10-22T10:45:00Z"),
        "2026-10-22T11:05:00Z"
    );
    assert_eq!(
        utc("0 0 31 * *", "2026-04-15T00:00:00Z"),
        "2026-05-31T00:00:00Z"
    );
    assert_eq!(
        utc("59 23 31 12 *", "2026-12-31T23:58:00Z"),
        "2026-12-31T23:59:00Z"
    );
    assert_eq!(
        utc("0 0 1 1 *", "2026-12-31T23:59:00Z"),
        "2027-01-01T00:00:00Z"
    );
    assert_eq!(
        utc("0 0 29 2 *", "2026-03-01T00:00:00Z"),
        "2028-02-29T00:00:00Z"
    );
}

#[test]
fn day_of_month_and_day_of_week_combine_as_in_vixie_cron() {
    // 2026-10-08 is a Thursday. Both restricted: the 1st to 7th or any
    // Monday, so the next Monday, not November's first week.
    assert_eq!(
        utc("0 0 1-7 * 1", "2026-10-08T00:00:00Z"),
        "2026-10-12T00:00:00Z"
    );
    // The 13th or a Friday.
    assert_eq!(
        utc("0 0 13 * 5", "2026-10-01T00:00:00Z"),
        "2026-10-02T00:00:00Z"
    );
    // A day-of-week field that starts with `*` restricts with AND: the 1st
    // to 7th that is also a Sunday, Tuesday, Thursday, or Saturday.
    assert_eq!(
        utc("0 0 1-7 * */2", "2026-10-31T00:00:00Z"),
        "2026-11-01T00:00:00Z"
    );
    assert_eq!(
        utc("0 0 1-7 * */2", "2026-11-01T00:00:00Z"),
        "2026-11-03T00:00:00Z"
    );
    // An unrestricted day of month leaves the day of week alone.
    assert_eq!(
        utc("0 0 * * 5", "2026-10-02T00:00:00Z"),
        "2026-10-09T00:00:00Z"
    );
}

#[test]
fn names_and_sunday_as_seven_read_as_numbers() {
    // 2026-10-24 is a Saturday.
    assert_eq!(
        utc("0 9 * * mon-fri", "2026-10-24T00:00:00Z"),
        "2026-10-26T09:00:00Z"
    );
    assert_eq!(
        utc("0 9 * * 7", "2026-10-24T00:00:00Z"),
        "2026-10-25T09:00:00Z"
    );
    assert_eq!(
        utc("0 9 * * SUN", "2026-10-24T00:00:00Z"),
        "2026-10-25T09:00:00Z"
    );
    assert_eq!(
        utc("0 9 1 Jan *", "2026-10-24T00:00:00Z"),
        "2027-01-01T09:00:00Z"
    );
}

#[test]
fn a_local_time_the_clock_skips_fires_where_the_gap_lands() {
    // New York springs forward at 02:00 on 2026-03-08: 02:30 does not
    // exist and maps to 03:30 EDT.
    let zone = new_york();
    assert_eq!(
        next("30 2 * * *", "2026-03-08T05:00:00Z", &zone).to_string(),
        "2026-03-08T07:30:00Z"
    );
    assert_eq!(
        next("30 2 * * *", "2026-03-08T07:30:00Z", &zone).to_string(),
        "2026-03-09T06:30:00Z"
    );
}

#[test]
fn a_local_time_the_clock_repeats_fires_once() {
    // New York falls back at 02:00 on 2026-11-01: 01:30 happens at 05:30Z
    // (EDT) and again at 06:30Z (EST); the job fires at the first only.
    let zone = new_york();
    let first = next("30 1 * * *", "2026-11-01T04:00:00Z", &zone);
    assert_eq!(first.to_string(), "2026-11-01T05:30:00Z");
    assert_eq!(
        next("30 1 * * *", &first.to_string(), &zone).to_string(),
        "2026-11-02T06:30:00Z"
    );
}

/// Every fire of `expression` in New York after `after` up to and including
/// `until`.
fn fires_between(expression: &str, after: &str, until: &str) -> Vec<String> {
    let expr = CronExpr::parse(expression).expect("expression");
    let (zone, until) = (new_york(), at(until));
    let mut fires = Vec::new();
    let mut cursor = at(after);
    while let Some(next) = expr.next_after(cursor, &zone).filter(|next| *next <= until) {
        fires.push(next.to_string());
        cursor = next;
    }
    fires
}

#[test]
fn a_job_at_set_hours_fires_once_in_the_repeated_hour() {
    // New York falls back at 02:00 EDT on 2026-11-01 to 01:00 EST: 01:00 to
    // 01:59 happen at 05:00Z to 05:59Z and again at 06:00Z to 06:59Z.
    assert_eq!(
        fires_between(
            "*/30 1-2 * * *",
            "2026-11-01T04:00:00Z",
            "2026-11-01T08:00:00Z"
        ),
        [
            "2026-11-01T05:00:00Z",
            "2026-11-01T05:30:00Z",
            "2026-11-01T07:00:00Z",
            "2026-11-01T07:30:00Z",
        ]
    );
    // Asked during the second 01:00 hour, the next fire is 02:00 EST.
    assert_eq!(
        next("30 1 * * *", "2026-11-01T06:10:00Z", &new_york()).to_string(),
        "2026-11-02T06:30:00Z"
    );
}

#[test]
fn a_job_that_runs_every_hour_keeps_running_through_the_repeated_hour() {
    // Hourly: every real hour, the repeated 01:00 included.
    assert_eq!(
        fires_between("0 * * * *", "2026-11-01T03:30:00Z", "2026-11-01T07:00:00Z"),
        [
            "2026-11-01T04:00:00Z",
            "2026-11-01T05:00:00Z",
            "2026-11-01T06:00:00Z",
            "2026-11-01T07:00:00Z",
        ]
    );
    // Every minute: 01:31 EDT follows 01:30 EDT, and 01:00 EST follows 01:59
    // EDT, so none of the three hours' 180 minutes is skipped or doubled.
    let zone = new_york();
    assert_eq!(
        next("* * * * *", "2026-11-01T05:30:00Z", &zone).to_string(),
        "2026-11-01T05:31:00Z"
    );
    assert_eq!(
        next("* * * * *", "2026-11-01T05:59:00Z", &zone).to_string(),
        "2026-11-01T06:00:00Z"
    );
    assert_eq!(
        next("* * * * *", "2026-11-01T06:59:00Z", &zone).to_string(),
        "2026-11-01T07:00:00Z"
    );
    let every_minute = fires_between("* * * * *", "2026-11-01T04:00:00Z", "2026-11-01T07:00:00Z");
    assert_eq!(every_minute.len(), 180);
    assert!(every_minute.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn a_job_that_runs_every_hour_neither_doubles_nor_skips_across_the_gap() {
    // New York springs forward at 02:00 EST on 2026-03-08 to 03:00 EDT
    // (07:00Z): 02:00 maps onto 03:00 EDT, which fires once.
    assert_eq!(
        fires_between("0 * * * *", "2026-03-08T04:30:00Z", "2026-03-08T08:00:00Z"),
        [
            "2026-03-08T05:00:00Z",
            "2026-03-08T06:00:00Z",
            "2026-03-08T07:00:00Z",
            "2026-03-08T08:00:00Z",
        ]
    );
    let every_minute = fires_between("* * * * *", "2026-03-08T06:00:00Z", "2026-03-08T08:00:00Z");
    assert_eq!(every_minute.len(), 120);
    assert!(every_minute.windows(2).all(|pair| pair[0] < pair[1]));
    // A job at a time the gap skips fires where it lands, asked before the
    // gap or inside the hour it jumps to.
    for after in ["2026-03-08T06:59:00Z", "2026-03-08T07:10:00Z"] {
        assert_eq!(
            next("30 2 * * *", after, &new_york()).to_string(),
            "2026-03-08T07:30:00Z",
            "after {after}"
        );
    }
}

#[test]
fn fires_missed_across_a_clock_change_are_counted_in_real_hours() {
    let zone = new_york();
    let hourly = StoredSchedule::Cron("0 * * * *".into());
    let every_minute = StoredSchedule::Cron("* * * * *".into());
    // Down from 00:00 EDT to 01:30 EST: three hourly fires missed, the
    // first and the two after it.
    assert_eq!(
        1 + hourly.count_between(
            at("2026-11-01T04:00:00Z"),
            at("2026-11-01T06:30:00Z"),
            &zone,
            1000
        ),
        3
    );
    // Down from 01:00 EST to 01:30 EST: every minute between is missed, and
    // the latest within the grace is caught up.
    assert_eq!(
        every_minute.count_between(
            at("2026-11-01T06:00:00Z"),
            at("2026-11-01T06:30:00Z"),
            &zone,
            1000
        ),
        30
    );
    assert_eq!(
        every_minute
            .caught_up(
                at("2026-11-01T06:00:00Z"),
                at("2026-11-01T06:30:00Z"),
                std::time::Duration::from_secs(5 * 60),
                &zone,
                1000
            )
            .map(|fire| fire.to_string()),
        Some("2026-11-01T06:30:00Z".to_owned())
    );
    // Down across the spring gap, from 01:00 EST to 04:00 EDT: three.
    assert_eq!(
        hourly.count_between(
            at("2026-03-08T06:00:00Z"),
            at("2026-03-08T08:00:00Z"),
            &zone,
            1000
        ) + 1,
        3
    );
}

#[test]
fn the_caught_up_fire_is_the_latest_missed_one_within_the_grace() {
    let hourly = StoredSchedule::Cron("0 * * * *".into());
    let zone = TimeZone::UTC;
    let minutes = |count: u64| std::time::Duration::from_secs(count * 60);
    let caught_up = |schedule: &StoredSchedule, first: &str, until: &str, grace| {
        schedule
            .caught_up(at(first), at(until), grace, &zone, 1000)
            .map(|fire| fire.to_string())
    };
    // The latest of several missed fires, and one exactly at the window's
    // start.
    assert_eq!(
        caught_up(
            &hourly,
            "2026-10-22T00:00:00Z",
            "2026-10-22T05:10:00Z",
            minutes(15)
        ),
        Some("2026-10-22T05:00:00Z".to_owned())
    );
    assert_eq!(
        caught_up(
            &hourly,
            "2026-10-22T00:00:00Z",
            "2026-10-22T05:10:00Z",
            minutes(10)
        ),
        Some("2026-10-22T05:00:00Z".to_owned())
    );
    // Outside the window, or with no grace, nothing is caught up.
    assert_eq!(
        caught_up(
            &hourly,
            "2026-10-22T00:00:00Z",
            "2026-10-22T05:10:00Z",
            minutes(9)
        ),
        None
    );
    assert_eq!(
        caught_up(
            &hourly,
            "2026-10-22T05:00:00Z",
            "2026-10-22T05:10:00Z",
            std::time::Duration::ZERO
        ),
        None
    );
    // A single missed fire, and a one-shot.
    assert_eq!(
        caught_up(
            &hourly,
            "2026-10-22T05:00:00Z",
            "2026-10-22T05:10:00Z",
            minutes(15)
        ),
        Some("2026-10-22T05:00:00Z".to_owned())
    );
    let once = StoredSchedule::At(at("2026-10-22T05:05:00Z"));
    assert_eq!(
        caught_up(
            &once,
            "2026-10-22T05:05:00Z",
            "2026-10-22T05:10:00Z",
            minutes(15)
        ),
        Some("2026-10-22T05:05:00Z".to_owned())
    );
    assert_eq!(
        caught_up(
            &once,
            "2026-10-22T05:05:00Z",
            "2026-10-22T05:10:00Z",
            minutes(1)
        ),
        None
    );
}

#[test]
fn missed_fires_are_counted_between_two_times() {
    let expr = CronExpr::parse("0 * * * *").expect("hourly");
    let zone = TimeZone::UTC;
    assert_eq!(
        expr.count_between(
            at("2026-10-22T00:00:00Z"),
            at("2026-10-22T05:00:00Z"),
            &zone,
            100
        ),
        5
    );
    assert_eq!(
        expr.count_between(
            at("2026-10-22T00:00:00Z"),
            at("2026-10-22T05:00:00Z"),
            &zone,
            3
        ),
        3
    );
    assert_eq!(
        expr.count_between(
            at("2026-10-22T00:00:00Z"),
            at("2026-10-22T00:59:59Z"),
            &zone,
            100
        ),
        0
    );
}

#[test]
fn delays_take_whole_numbers_from_one_second_to_a_year() {
    for (text, seconds) in [
        ("1s", 1),
        ("10m", 600),
        ("2h", 7200),
        ("365d", 365 * 86_400),
    ] {
        assert_eq!(
            parse_delay(text).expect(text).get_seconds(),
            seconds,
            "{text}"
        );
    }
    for text in [
        "0s", "366d", "8761h", "1w", "", "s", "1.5h", "-1s", "+1s", " 1s", "1 s",
    ] {
        assert!(parse_delay(text).is_err(), "{text:?} should be refused");
    }
}

fn job(id: &str, schedule: StoredSchedule) -> StoredJob {
    StoredJob {
        id: CronJobId::new(id).expect("job id"),
        name: None,
        prompt: "Check the build.".into(),
        schedule,
        max_runs: CronMaxRuns::Unlimited,
        target: StoredTarget::Session(SessionId::new_v7()),
        delivery: Some(ProducerDeliveryMode::Queue),
        permission_mode: None,
        max_consecutive_failures: None,
        enabled: true,
        disabled_reason: None,
        created_by: CronActor::User,
        created_at: at("2026-10-22T00:00:00Z"),
        next_fire: Some(at("2026-10-23T03:00:00Z")),
        runs: 0,
        consecutive_failures: 0,
        last_fire: None,
        history: Vec::new(),
        threads: crate::threads::ThreadMap::default(),
    }
}

#[test]
fn one_shot_schedules_fire_only_after_their_time() {
    let schedule = StoredSchedule::At(at("2026-10-22T12:00:00Z"));
    let zone = TimeZone::UTC;
    assert_eq!(
        schedule.next_after(at("2026-10-22T11:59:59Z"), &zone),
        Some(at("2026-10-22T12:00:00Z"))
    );
    assert_eq!(schedule.next_after(at("2026-10-22T12:00:00Z"), &zone), None);
    assert_eq!(
        schedule.count_between(
            at("2026-10-22T11:00:00Z"),
            at("2026-10-22T13:00:00Z"),
            &zone,
            9
        ),
        1
    );
}

#[test]
fn the_history_keeps_the_latest_fires() {
    let mut job = job("cron_aaaaaaa1", StoredSchedule::Cron("0 3 * * *".into()));
    for day in 1..=5 {
        job.record(
            StoredFire::skipped(
                None,
                at(&format!("2026-10-0{day}T03:00:00Z")),
                StoredSkip::FiringDisabled,
            ),
            3,
        );
    }
    let kept = job
        .history
        .iter()
        .map(|fire| fire.fired_at.to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        [
            "2026-10-03T03:00:00Z",
            "2026-10-04T03:00:00Z",
            "2026-10-05T03:00:00Z"
        ]
    );
}

#[test]
fn failures_disable_a_job_at_its_limit() {
    let mut job = job("cron_aaaaaaa2", StoredSchedule::Cron("0 3 * * *".into()));
    job.count_failure(3);
    job.count_failure(3);
    assert!(job.enabled);
    job.count_failure(3);
    assert!(!job.enabled);
    assert_eq!(
        job.disabled_reason,
        Some(StoredDisabled::Failed { failures: 3 })
    );
    assert_eq!(job.next_fire, None);

    // The job's own limit overrides the configured one.
    let mut job = job_with_limit(1);
    job.count_failure(5);
    assert!(!job.enabled);
    assert_eq!(
        job.disabled_reason,
        Some(StoredDisabled::Failed { failures: 1 })
    );
}

fn job_with_limit(limit: u32) -> StoredJob {
    let mut job = job("cron_aaaaaaa3", StoredSchedule::Cron("0 3 * * *".into()));
    job.max_consecutive_failures = Some(limit);
    job
}

#[test]
fn only_an_enabled_job_with_a_next_fire_keeps_its_session_waiting() {
    let mut job = job("cron_aaaaaaa4", StoredSchedule::Cron("0 3 * * *".into()));
    let session = job.target.session().expect("in-session job");
    assert!(job.waits_on(session));
    assert!(!job.waits_on(SessionId::new_v7()));
    job.disable(StoredDisabled::Disabled {
        by: CronActor::Agent(CronAgentActor {
            agent: AgentId::new("builder").expect("agent"),
            session,
        }),
    });
    assert!(!job.waits_on(session));
}

#[test]
fn the_store_round_trips_and_refuses_unknown_fields() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = CronStore::open(directory.path()).expect("no file yet");
    assert!(store.jobs().is_empty());
    let saved = job("cron_aaaaaaa5", StoredSchedule::Cron("0 3 * * *".into()));
    let session = saved.target.session().expect("in-session job");
    let ((), changed) = store
        .mutate(|jobs| {
            jobs.push(saved.clone());
            Ok(())
        })
        .expect("written");
    assert_eq!(changed.sessions, [session]);
    let reopened = CronStore::open(directory.path()).expect("read back");
    assert_eq!(reopened.jobs(), std::slice::from_ref(&saved));
    assert!(reopened.waits_on(session));
    assert_eq!(reopened.earliest_fire(), Some(at("2026-10-23T03:00:00Z")));

    let path = directory.path().join(super::CRONS_FILE);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("json");
    value["jobs"][0]["colour"] = serde_json::json!("blue");
    std::fs::write(&path, serde_json::to_vec(&value).expect("json")).expect("rewritten");
    assert!(CronStore::open(directory.path()).is_err());

    value["jobs"][0]
        .as_object_mut()
        .expect("job")
        .remove("colour");
    value["version"] = serde_json::json!(4);
    std::fs::write(&path, serde_json::to_vec(&value).expect("json")).expect("rewritten");
    assert!(CronStore::open(directory.path()).is_err());
}

/// A version-2 file's pin loses its `variant`, one without a variant and a
/// template without a pin load as they were, and the file is version 3 at
/// its next change (`docs/site/specs/delegate-model-effort.md` section 10).
#[test]
fn a_version_2_store_loses_its_pins_variants_and_is_written_as_version_3() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = CronStore::open(directory.path()).expect("no file yet");
    let new_job = |id: &str, model: Option<cookie_agent_protocol::JobModel>| {
        let mut saved = job(id, StoredSchedule::Cron("0 3 * * *".into()));
        saved.target = StoredTarget::New(
            cookie_agent_protocol::CronTemplate {
                model,
                ..cookie_agent_protocol::CronTemplate::for_agent("primary".parse().unwrap())
            }
            .into(),
        );
        saved
    };
    let pin = |model: &str| {
        Some(cookie_agent_protocol::JobModel {
            model: Some(model.to_owned()),
            effort: None,
        })
    };
    store
        .mutate(|jobs| {
            jobs.push(new_job("cron_aaaaaaa1", pin("openai/gpt-6.2-sol")));
            jobs.push(new_job("cron_aaaaaaa2", pin("openai/gpt-6.2-sol")));
            jobs.push(new_job("cron_aaaaaaa3", None));
            Ok(())
        })
        .expect("written");
    let path = directory.path().join(super::CRONS_FILE);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("json");
    assert_eq!(value["version"], 3);
    value["version"] = serde_json::json!(2);
    value["jobs"][0]["target"]["new"]["model"]["variant"] = serde_json::json!("high");
    std::fs::write(&path, serde_json::to_vec(&value).expect("json")).expect("rewritten");

    let reopened = CronStore::open(directory.path()).expect("a version-2 file loads");
    let models = reopened
        .jobs()
        .iter()
        .map(|job| {
            job.target
                .template()
                .and_then(|template| template.model.clone())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        models,
        [pin("openai/gpt-6.2-sol"), pin("openai/gpt-6.2-sol"), None]
    );
    // Still version 2 on disk until something changes.
    let on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("json");
    assert_eq!(on_disk["version"], 2);
    reopened
        .mutate(|jobs| {
            jobs[2].prompt = "Changed.".into();
            Ok(())
        })
        .expect("written");
    let on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("json");
    assert_eq!(on_disk["version"], 3);
    assert!(
        on_disk["jobs"][0]["target"]["new"]["model"]
            .get("variant")
            .is_none()
    );
}
