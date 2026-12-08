//! `[restart_recovery]` (`docs/site/specs/restart-recovery.md` section 7).

use std::{fs, time::Duration};

use cookie_agent_config::{ConfigError, LoadedConfiguration, load_from_user_root};

fn load(text: &str) -> Result<LoadedConfiguration, ConfigError> {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("config.toml"), text).expect("config");
    load_from_user_root(Some(directory.path()))
}

#[test]
fn the_table_reads_auto_resume_and_the_window() {
    for (setting, auto_resume, window) in [
        (
            "auto_resume = true\nscan_window = \"12h\"",
            true,
            Some(Duration::from_secs(12 * 3_600)),
        ),
        (
            "auto_resume = false\nscan_window = \"2d\"",
            false,
            Some(Duration::from_secs(2 * 86_400)),
        ),
        (
            "auto_resume = true\nscan_window = \"1500ms\"",
            true,
            Some(Duration::from_millis(1_500)),
        ),
    ] {
        let loaded = load(&format!("[restart_recovery]\n{setting}\n")).unwrap();
        let recovery = loaded.runtime.restart_recovery;
        assert_eq!(recovery.auto_resume, auto_resume, "{setting}");
        assert_eq!(recovery.scan_window.window(), window, "{setting}");
    }
}

/// `"0"`, and any duration of zero, turns the scan off.
#[test]
fn a_zero_window_turns_the_scan_off() {
    for zero in ["0", "0s", "0ms", "0d"] {
        let loaded = load(&format!("[restart_recovery]\nscan_window = \"{zero}\"\n")).unwrap();
        assert_eq!(
            loaded.runtime.restart_recovery.scan_window.window(),
            None,
            "{zero}"
        );
    }
}

#[test]
fn the_table_refuses_unknown_fields_and_bad_values() {
    for setting in [
        "auto_resum = true",
        "auto_resume = \"yes\"",
        "scan_window = 86400",
        "scan_window = \"1 day\"",
        "scan_window = \"-1d\"",
        "scan_window = \"1w\"",
        "scan_window = \"\"",
        "scan_window = \"never\"",
    ] {
        let text = format!("[restart_recovery]\n{setting}\n");
        assert!(load(&text).is_err(), "accepted {setting}");
    }
}
