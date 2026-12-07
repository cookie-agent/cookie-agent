//! Pinned root sessions (`docs/site/specs/session-pins-and-filters.md`):
//! the daemon keeps them; clients show `SessionMeta::pinned`, list them
//! with the sessions at work, and pin with `session.pin.set`.

/// What a status line says after pinning or unpinning `count` sessions.
#[must_use]
pub fn pinned_message(count: usize, pinned: bool) -> String {
    let (state, done) = if pinned {
        ("pinned", "Pinned")
    } else {
        ("unpinned", "Unpinned")
    };
    match count {
        0 => format!("Nothing changed: already {state}."),
        1 => format!("{done} 1 session."),
        count => format!("{done} {count} sessions."),
    }
}
