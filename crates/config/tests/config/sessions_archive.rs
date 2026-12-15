//! `[sessions.archive]` (`docs/site/specs/large-sessions.md` section 3.3).

use std::{fs, time::Duration};

use cookie_agent_config::{ConfigError, LoadedConfiguration, load_from_user_root};

fn load(text: &str) -> Result<LoadedConfiguration, ConfigError> {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("config.toml"), text).expect("config");
    load_from_user_root(Some(directory.path()))
}

#[test]
fn the_table_reads_each_limit() {
    let loaded = load(
        "[sessions.archive]\nauto = false\nroot_idle_hours = 2\nsubagent_idle_hours = 3\nsubagents_newer_sessions = 4\n",
    )
    .unwrap();
    let archive = loaded.runtime.sessions.archive;
    assert!(!archive.auto);
    assert_eq!(archive.root_idle(), Duration::from_secs(2 * 3_600));
    assert_eq!(archive.subagent_idle(), Duration::from_secs(3 * 3_600));
    assert_eq!(archive.newer_subagents(), Some(4));
}

/// 0 or less is no limit: no idle wait, and no "superseded" condition.
#[test]
fn zero_or_less_is_no_limit() {
    for value in [0, -1, -168] {
        let loaded = load(&format!(
            "[sessions.archive]\nroot_idle_hours = {value}\nsubagent_idle_hours = {value}\nsubagents_newer_sessions = {value}\n"
        ))
        .unwrap();
        let archive = loaded.runtime.sessions.archive;
        assert_eq!(archive.root_idle(), Duration::ZERO, "{value}");
        assert_eq!(archive.subagent_idle(), Duration::ZERO, "{value}");
        assert_eq!(archive.newer_subagents(), None, "{value}");
    }
    let one = load("[sessions.archive]\nsubagents_newer_sessions = 1\n").unwrap();
    assert_eq!(one.runtime.sessions.archive.newer_subagents(), Some(1));
}

#[test]
fn the_tables_refuse_unknown_fields_and_bad_values() {
    for text in [
        "[sessions]\narchived = true\n",
        "[sessions.archive]\nautomatic = true\n",
        "[sessions.archive]\nauto = \"yes\"\n",
        "[sessions.archive]\nroot_idle_hours = \"7d\"\n",
        "[sessions.archive]\nsubagent_idle_hours = 1.5\n",
        "[sessions.archive]\nsubagents_newer_sessions = \"never\"\n",
        "sessions = 1\n",
    ] {
        assert!(load(text).is_err(), "accepted {text}");
    }
}
