use std::{fs, time::Duration};

use cookie_agent_config::{ConfigError, LoadedConfiguration, load_from_user_root};

fn load(text: &str) -> Result<LoadedConfiguration, ConfigError> {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("config.toml"), text).expect("config");
    load_from_user_root(Some(directory.path()))
}

#[test]
fn snapshot_interval_defaults_to_one_minute() {
    let expected = Duration::from_secs(60);
    let built_in = load_from_user_root(None).unwrap();
    assert_eq!(built_in.runtime.usage.snapshot_interval, expected);
    for text in ["", "[usage]\n"] {
        assert_eq!(
            load(text).unwrap().runtime.usage.snapshot_interval,
            expected
        );
    }
}

#[test]
fn authored_snapshot_interval_overrides_the_default() {
    for (value, expected) in [
        ("1500ms", Duration::from_millis(1_500)),
        ("30s", Duration::from_secs(30)),
        ("10m", Duration::from_secs(600)),
        ("1h", Duration::from_secs(3_600)),
        ("2d", Duration::from_secs(172_800)),
        ("0", Duration::ZERO),
        ("0s", Duration::ZERO),
        ("0ms", Duration::ZERO),
    ] {
        let loaded = load(&format!("[usage]\nsnapshot_interval = \"{value}\"\n")).unwrap();
        assert_eq!(loaded.runtime.usage.snapshot_interval, expected, "{value}");
    }
}

#[test]
fn malformed_snapshot_intervals_are_rejected() {
    for value in [
        "0",
        "60",
        "1.5",
        "false",
        "[\"1m\"]",
        "{ seconds = 60 }",
        "\"\"",
        "\"60\"",
        "\"-1m\"",
        "\"1.5m\"",
        "\"1 m\"",
        "\"1w\"",
        "\"1h30m\"",
        "\"18446744073709551615s\"",
        "\"18446744073709551616ms\"",
    ] {
        let result = load(&format!("[usage]\nsnapshot_interval = {value}\n"));
        assert!(matches!(result, Err(ConfigError::Toml(_))), "{value}");
    }
}

#[test]
fn usage_requires_a_top_level_table_with_known_keys() {
    for text in [
        "usage = \"1m\"\n",
        "usage = []\n",
        "usage = [\"1m\"]\n",
        "[usage]\nsnapshott_interval = \"1m\"\n",
        "[usage.other]\n",
        "[runtime.usage]\nsnapshot_interval = \"1m\"\n",
    ] {
        assert!(matches!(load(text), Err(ConfigError::Toml(_))), "{text}");
    }
}
