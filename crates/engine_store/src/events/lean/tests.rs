use serde_json::json;

use std::fs;

use super::*;

const COMMAND: &str = "cd unienv-sim/packages/unienv-sim/src/unienv_sim && nl -ba remote/endpoint.py | sed -n '30,55p;120,188p;275,355p'; nl -ba remote/proxy.py | sed -n '370,457p;486,520p'; rg -n '_step_interval|control_interval|RemoteClient|connect_timeout' .";

fn started(id: &str) -> Value {
    json!({
        "type": "tool_call_started",
        "tool_call_id": id,
        "presentation": {
            "arguments": [{"type": "code", "language": "sh", "text": format!("{COMMAND} ")}],
            "hint": "shell",
            "primary_argument": COMMAND,
            "title": format!("Run `{}…`", &COMMAND[..200]),
        }
    })
}

fn requested(call: &str, approval: &str) -> Value {
    json!({
        "type": "approval_requested",
        "request": {
            "approval_id": approval,
            "tool_call_id": call,
            "evaluations": [{"effect": "ask", "trace": {"normalized_resource": COMMAND, "candidates": []}}],
            "operation": {"resources": [{"boundary": {"prefix": COMMAND, "type": "command_prefix"}}]},
        }
    })
}

fn evaluated(approval: &str, evaluations: Value) -> Value {
    json!({
        "type": "approval_step",
        "approval_id": approval,
        "step": {"type": "evaluated", "decision": {"decision": "allow", "evaluations": evaluations}}
    })
}

/// Encodes `records` as a log in memory, one line each, then reads every
/// line back with `reader`, returning the lines and what each read as.
fn round_trip(records: &[Value]) -> (Vec<Value>, Vec<u8>) {
    let mut writer = Referents::default();
    let mut file = Vec::new();
    let mut stored = Vec::new();
    for (index, payload) in records.iter().enumerate() {
        let mut line = payload.clone();
        encode(
            &mut line,
            index as u64 + 1,
            Some(file.len() as u64),
            &mut writer,
        );
        let bytes = serde_json::to_vec(&json!({"seq": index + 1, "payload": line})).unwrap();
        file.extend_from_slice(&bytes);
        file.push(b'\n');
        stored.push(line);
    }
    (stored, file)
}

struct InMemory<'a> {
    file: &'a [u8],
    referents: &'a Referents,
    seeks: usize,
}

impl Resolve for InMemory<'_> {
    fn payload(&mut self, seq: u64, start: Option<u64>, depth: usize) -> Option<Arc<Value>> {
        if let Some(referent) = self.referents.by_seq(seq) {
            return Some(Arc::clone(&referent.payload));
        }
        let start = usize::try_from(start?).ok()?;
        self.seeks += 1;
        let end = start + self.file[start..].iter().position(|byte| *byte == b'\n')?;
        read_referent(&self.file[start..end], seq, start as u64, self, depth).map(Arc::new)
    }

    fn fetch(&mut self, _: &str) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::NotFound.into())
    }
}

/// Reads the lines of `file` from the line at `from` (0-based), keeping the
/// open records as a reader does: each record as read, and the seeks made.
fn read_from(file: &[u8], from: usize) -> (Vec<Value>, usize) {
    let mut referents = Referents::default();
    let mut read = Vec::new();
    let mut seeks = 0;
    let mut start = 0_u64;
    for (index, line) in file.split_inclusive(|byte| *byte == b'\n').enumerate() {
        let line_start = start;
        start += line.len() as u64;
        if index < from {
            continue;
        }
        let mut value = serde_json::from_slice::<Value>(&line[..line.len() - 1]).unwrap();
        let seq = value["seq"].as_u64().unwrap();
        let payload = &mut value["payload"];
        assert_eq!(has_references(line), payload.get(SAME_AS).is_some());
        let mut resolver = InMemory {
            file,
            referents: &referents,
            seeks: 0,
        };
        restore(payload, Some(line_start), &mut resolver).unwrap();
        seeks += resolver.seeks;
        referents.note(seq, Some(line_start), payload);
        read.push(payload.clone());
    }
    (read, seeks)
}

#[test]
fn a_lean_record_reads_back_as_it_was_from_any_line_with_at_most_a_seek_each() {
    let evaluations = requested("call", "approval")["request"]["evaluations"].clone();
    let records = vec![
        json!({"type": "session_created"}),
        started("call"),
        requested("call", "approval"),
        evaluated("approval", evaluations),
        json!({"type": "approval_finalized", "approval_id": "approval"}),
        json!({"type": "tool_call_terminated", "tool_call_id": "call"}),
    ];
    let (stored, file) = round_trip(&records);
    // The title and primary argument copy the arguments; the request copies
    // the call; the step copies the request's evaluations.
    assert!(stored[1]["presentation"].get("title").is_none());
    assert!(stored[1]["presentation"].get("primary_argument").is_none());
    assert!(
        stored[2]["request"]["operation"]["resources"][0]["boundary"]
            .get("prefix")
            .is_none()
    );
    assert!(stored[3]["step"]["decision"].get("evaluations").is_none());
    assert!(
        file.len()
            < records
                .iter()
                .map(|record| record.to_string().len())
                .sum::<usize>()
    );

    let (whole, seeks) = read_from(&file, 0);
    assert_eq!(whole, records);
    assert_eq!(seeks, 0, "a reader from the start holds what is open");
    // A reader that starts at each line, as a page or a window does, reads
    // the same, finding what came before with one seek per record named.
    for from in 1..records.len() {
        let (read, seeks) = read_from(&file, from);
        assert_eq!(read, records[from..], "read from line {from}");
        assert!(seeks <= 2, "{seeks} seeks from line {from}");
    }
}

#[test]
fn a_record_refers_only_to_what_is_still_open_and_saves_bytes() {
    let records = vec![
        json!({"type": "session_created"}),
        started("call"),
        json!({"type": "tool_call_terminated", "tool_call_id": "call"}),
        // After its call ended: stored whole.
        requested("call", "late"),
        // A short command is not worth a reference.
        json!({"type": "tool_call_started", "tool_call_id": "short",
               "presentation": {"arguments": [{"type": "code", "text": "ls"}],
                                "primary_argument": "ls", "title": "Run `ls`"}}),
    ];
    let (stored, file) = round_trip(&records);
    assert_eq!(stored[3], records[3]);
    assert_eq!(stored[4], records[4]);
    assert_eq!(read_from(&file, 0).0, records);
}

#[test]
fn a_damaged_reference_fails_instead_of_reading_otherwise() {
    let records = vec![started("call"), requested("call", "approval")];
    let (_, file) = round_trip(&records);
    let text = String::from_utf8(file).unwrap();
    // The request's line now names a record that is not where it says.
    let moved = text.replacen("\"back\":", "\"back\":1", 1);
    let second = moved.lines().nth(1).unwrap();
    let mut value = serde_json::from_str::<Value>(second).unwrap();
    let referents = Referents::default();
    let mut resolver = InMemory {
        file: moved.as_bytes(),
        referents: &referents,
        seeks: 0,
    };
    let start = moved.find('\n').unwrap() as u64 + 1;
    assert!(restore(&mut value["payload"], Some(start), &mut resolver).is_err());
}

#[test]
fn a_rebased_reference_names_where_its_record_moved() {
    let mut line = json!({"payload": {"same_as": [
        {"at": "/a", "seq": 3, "back": 100, "from": "/b"},
        {"at": "/c", "from": "/a"},
    ]}});
    assert!(!rebase(&mut line.clone(), 500, |_| Some(400)));
    assert!(rebase(&mut line, 600, |_| Some(400)));
    assert_eq!(line["payload"]["same_as"][0]["back"], json!(200));
}

#[test]
fn splicing_finds_whole_parts_and_shortened_starts() {
    let source = "a".repeat(40) + &"b".repeat(40);
    assert_eq!(
        splice(&format!("x{source}y"), &source),
        Some((None, "x", "y"))
    );
    assert_eq!(
        splice(&source[3..70], &source),
        Some((Some((3, 70)), "", ""))
    );
    assert_eq!(
        splice(&format!("Run `{}…`", &source[..50]), &source),
        Some((Some((0, 50)), "Run `", "…`"))
    );
    // Multi-byte text is cut only where characters start.
    let wide = "é".repeat(60);
    let (range, ..) = splice(&format!("[{}]", &wide[..62]), &wide).unwrap();
    assert!(range.is_some_and(|(_, end)| wide.is_char_boundary(end)));
}

/// The golden coding log, recorded in format 8, read from every record on as a
/// pass over the file reads an older page: each pass reads what a whole read
/// does, seeking only for the records still open where it starts.
#[test]
fn a_pass_from_any_record_of_a_lean_golden_log_reads_as_the_whole_log() {
    use crate::events::{EventLog, history::History};
    let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures/history")
        // The newest recorded goldens; format 9's are recorded in phase 7.
        .join(cookie_agent_protocol::CONVERTED_HISTORY_FORMAT.to_string())
        .join("coding/01a276c0-6d2a-7303-93a7-7994c35c96c6");
    let directory = tempfile::tempdir().expect("a temporary directory");
    let root = directory
        .path()
        .join("01a276c0-6d2a-7303-93a7-7994c35c96c6");
    fs::create_dir_all(root.join("blobs")).unwrap();
    fs::copy(golden.join("events.jsonl"), root.join("events.jsonl")).unwrap();
    for entry in fs::read_dir(golden.join("blobs"))
        .into_iter()
        .flatten()
        .flatten()
    {
        fs::copy(entry.path(), root.join("blobs").join(entry.file_name())).unwrap();
    }
    let bytes = fs::read(root.join("events.jsonl")).unwrap();
    let referring = bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| has_references(line) && memchr::memmem::find(line, b"\"back\":").is_some())
        .count();
    assert!(referring > 0, "the golden log refers across records");
    let session = "01a276c0-6d2a-7303-93a7-7994c35c96c6".parse().unwrap();
    let log = EventLog::open_read_only(root.join("events.jsonl"), session).expect("opens");
    let whole = log.event_snapshot();
    let tip = whole.last().unwrap().seq;
    let mut starts = std::collections::HashMap::new();
    let mut at = 0;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let record: Value = serde_json::from_slice(line).unwrap();
        starts.insert(record["seq"].as_u64().unwrap(), at);
        at += line.len() as u64;
    }
    take_seeks();
    let mut sought = 0;
    for (index, from) in whole.iter().map(|event| event.seq).enumerate() {
        // As if the log marked every line: the pass starts right at `from`.
        let mut range = log.file_range(&log.storage(), from, tip + 1);
        if let Some(range) = range.as_mut() {
            range.offset = starts[&from];
        }
        let read = History::with_file(None, range, Arc::default(), 0, 0)
            .collect::<Result<Vec<_>, _>>()
            .expect("the pass reads");
        assert_eq!(read, whole[index..], "a pass from {from}");
        let seeks = take_seeks();
        assert!(seeks <= 2, "{seeks} seeks from {from}");
        sought += seeks;
        if from == 1 {
            assert_eq!(seeks, 0, "a pass from the start seeks nothing");
        }
    }
    assert!(sought > 0, "some pass starts inside an open call");
}

/// Not a test: measures a log of the store and its lean copy. Run with
/// `LEAN_MEASURE=<dir>` holding `full/<root>/subagents/<id>/events.jsonl` (a
/// copy, with the blobs it names under `full/<root>/blobs`) and an empty
/// `lean/<root>/subagents/<id>/`:
/// `cargo nextest run -p cookie_agent_engine_store --run-ignored only -E 'test(measure_)'`.
#[test]
#[ignore = "measures copies of real logs"]
fn measure_a_lean_copy() {
    use crate::events::{EventLog, load_whole_records, stored_line};
    use std::io::Write as _;
    let Ok(dir) = std::env::var("LEAN_MEASURE") else {
        return;
    };
    let full = find_log(&Path::new(&dir).join("full"));
    let lean = Path::new(&dir)
        .join("lean")
        .join(full.strip_prefix(Path::new(&dir).join("full")).unwrap());
    let records = load_whole_records(&full).expect("the copy reads");
    let mut writer = io::BufWriter::new(File::create(&lean).unwrap());
    let mut referents = Referents::default();
    let mut written = 0_u64;
    cookie_agent_protocol::write_stored_history(|| {
        for mut record in records {
            // As this build writes it: the build named at creation and run
            // starts only.
            record.engine_version = record
                .engine_version
                .filter(|_| crate::events::stamped_engine_version(&record.payload).is_some());
            if let cookie_agent_protocol::EventPayload::SessionCreated { history_format, .. } =
                &mut record.payload
            {
                *history_format = cookie_agent_protocol::HISTORY_FORMAT;
            }
            let mut line = stored_line(
                &record,
                Some((&mut referents, Some(written))),
                &mut |_, _| {},
            )
            .unwrap();
            line.push(b'\n');
            writer.write_all(&line).unwrap();
            written += line.len() as u64;
        }
    });
    writer.flush().unwrap();
    for path in [&full, &lean] {
        let session = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let _ = EventLog::open_read_only(path.clone(), session).expect("warm the page cache");
        // The fastest of three, on a shared machine.
        let mut open = std::time::Duration::MAX;
        for _ in 0..2 {
            let started = std::time::Instant::now();
            drop(EventLog::open_read_only(path.clone(), session).expect("opens"));
            open = open.min(started.elapsed());
        }
        let started = std::time::Instant::now();
        let log = EventLog::open_read_only(path.clone(), session).expect("opens");
        let open = open.min(started.elapsed());
        let budget = cookie_agent_protocol::history_window_bytes(None);
        let view = cookie_agent_protocol::EventsView::Display;
        let started = std::time::Instant::now();
        let mut cursor = log
            .newest_pass()
            .unwrap()
            .tail_window(view, budget)
            .unwrap()
            .older_cursor;
        let tail = started.elapsed();
        let mut pages = Vec::new();
        while let Some(before) = cursor
            && pages.len() < 40
        {
            let started = std::time::Instant::now();
            let page = log.older_page(before, view, budget, false).unwrap();
            pages.push(started.elapsed());
            cursor = page.window.older_cursor;
        }
        pages.sort();
        eprintln!(
            "{}: {} bytes, open {open:?}, tail window {tail:?}, {} older pages: median {:?}, max {:?}, {} diagnostics",
            path.display(),
            fs::metadata(path).unwrap().len(),
            pages.len(),
            pages.get(pages.len() / 2),
            pages.last(),
            log.diagnostics().len(),
        );
        drop(log);
    }
}

/// Not a test: opens the log under `LEAN_MEASURE_LOG` once, for its resident
/// memory, which only a process of its own measures.
#[test]
#[ignore = "measures copies of real logs"]
fn measure_resident_memory() {
    let Ok(path) = std::env::var("LEAN_MEASURE_LOG") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let rss = || {
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("VmRSS") || line.starts_with("VmHWM"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    eprintln!("before: {}", rss());
    let session = path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let log = crate::events::EventLog::open_read_only(path.clone(), session).expect("opens");
    eprintln!("held: {} ({} diagnostics)", rss(), log.diagnostics().len());
}

fn find_log(dir: &Path) -> std::path::PathBuf {
    fn find(dir: &Path) -> Option<std::path::PathBuf> {
        fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                find(&path)
            } else {
                path.file_name()
                    .is_some_and(|name| name == "events.jsonl")
                    .then_some(path)
            }
        })
    }
    find(dir).unwrap_or_else(|| panic!("no log under {}", dir.display()))
}
