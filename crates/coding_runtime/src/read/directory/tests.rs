use cookie_agent_protocol::{DisplayBlock, validate_display};
use cookie_agent_runtime_api::text_tools::UNBOUNDED_LIMIT;

use super::*;

#[test]
fn unlimited_directory_page_resumes_after_the_byte_cut_not_the_display_cut() {
    let path = Path::new("/tree");
    let suffix = "é".repeat(120);
    let entries = (0..13_000)
        .map(|index| (format!("{index:05}-{suffix}"), index % 3 == 0))
        .collect::<Vec<_>>();
    let first = result(
        path,
        &entries,
        LineRequest::new(Some(-12_000), Some(0)).unwrap(),
    )
    .unwrap();
    let shown = first.metadata["shown"].as_u64().unwrap() as usize;
    let start = 1_000;
    let end = start + shown;
    assert!((1..12_000).contains(&shown));
    assert_eq!(
        first.metadata,
        serde_json::json!({
            "kind": "directory",
            "offset": start + 1,
            "limit": UNBOUNDED_LIMIT,
            "shown": shown,
            "total_entries": entries.len(),
            "next_offset": end + 1,
        })
    );
    let (body, footer) = first.output.split_once(CLOSE_ENTRIES).unwrap();
    assert_eq!(
        footer,
        format!(
            "\n[{} more entries; continue with offset={}]",
            entries.len() - end,
            end + 1,
        )
    );
    let lines = body.split_once(OPEN_ENTRIES).unwrap().1.lines();
    assert!(
        lines.eq(entries[start..end].iter().map(|(name, directory)| {
            if *directory {
                format!("{name}/")
            } else {
                name.clone()
            }
        }))
    );
    assert!(first.output.len() <= MAX_PAGE_BYTES);
    assert!(first.output.len() + entry_bytes(&entries[end]) > MAX_PAGE_BYTES);
    first.validate().unwrap();

    let [
        Open::Known(DisplayBlock::Table {
            rows, omitted_rows, ..
        }),
    ] = first.display.as_slice()
    else {
        panic!("expected a display table");
    };
    assert!((1..shown).contains(&rows.len()));
    assert_eq!(*omitted_rows, Some((shown - rows.len()) as u64));
    for (row, (name, directory)) in rows.iter().zip(&entries[start..end]) {
        assert_eq!(row[0], *name);
        assert_eq!(row[1], if *directory { "directory" } else { "file" });
    }
    validate_display(&first.display).unwrap();

    let next = result(
        path,
        &entries,
        LineRequest::new(Some((end + 1) as i64), Some(0)).unwrap(),
    )
    .unwrap();
    let next_body = next.output.split_once(OPEN_ENTRIES).unwrap().1;
    assert!(next_body.starts_with(&entries[end].0));
    assert!(next_body.ends_with(CLOSE_ENTRIES));
    assert_eq!(next.metadata["shown"], entries.len() - end);
    assert!(next.metadata["next_offset"].is_null());
    next.validate().unwrap();
}

#[test]
fn directory_output_accounts_for_the_exact_footer_and_does_not_reserve_it_at_eof() {
    let header_bytes = OPEN_PATH.len() + "/tree".len() + OPEN_ENTRIES.len();
    let entry_budget = MAX_PAGE_BYTES - header_bytes - CLOSE_ENTRIES.len();
    let mut entries = vec![("a".into(), false), ("b".repeat(entry_budget - 3), false)];
    let path = Path::new("/tree");
    let request = LineRequest::new(None, Some(0)).unwrap();
    let complete = result(path, &entries, request).unwrap();
    assert_eq!(complete.output.len(), MAX_PAGE_BYTES);
    assert_eq!(complete.metadata["shown"], 2);
    assert!(complete.metadata["next_offset"].is_null());

    entries.push(("c".into(), false));
    let partial = result(path, &entries, request).unwrap();
    assert!(
        partial
            .output
            .ends_with("a\n</entries>\n[2 more entries; continue with offset=2]")
    );
    assert_eq!(partial.metadata["shown"], 1);
    assert_eq!(partial.metadata["next_offset"], 2);
    let next = LineRequest::new(Some(2), Some(0)).unwrap();
    // The two remaining entries also exactly fill a page: at EOF the
    // continuation costs nothing. A further entry makes the footer necessary.
    let rest = result(path, &entries, next).unwrap();
    assert_eq!(rest.output.len(), MAX_PAGE_BYTES);
    assert_eq!(rest.metadata["shown"], 2);
    assert!(rest.metadata["next_offset"].is_null());
    entries.push(("d".into(), false));
    assert!(result(path, &entries, next).is_err());
}
