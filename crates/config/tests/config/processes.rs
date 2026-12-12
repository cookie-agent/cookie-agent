//! `[processes]` and `[runtimes.<id>.processes]` (job scopes spec
//! section 5).

use std::fs;

use cookie_agent_config::load_from_user_root;
use cookie_agent_protocol::runtime_protocol::{ProcessSettings, SystemdScopes};

fn root(config: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("config.toml"), config).expect("config");
    directory
}

fn settings(systemd_scopes: SystemdScopes, jobs_memory_high: &str) -> ProcessSettings {
    ProcessSettings {
        systemd_scopes,
        jobs_memory_high: jobs_memory_high.to_owned(),
    }
}

#[test]
fn every_key_is_read_and_applies_to_every_runtime() {
    let directory = root("[processes]\nsystemd_scopes = \"off\"\njobs_memory_high = \"100G\"\n");
    let loaded = load_from_user_root(Some(directory.path())).expect("loads");
    let expected = settings(SystemdScopes::Off, "100G");
    assert_eq!(loaded.runtime.processes.settings(), expected);
    assert_eq!(loaded.processes("local").settings(), expected);
    assert_eq!(loaded.processes("labpc").settings(), expected);
}

#[test]
fn a_runtime_table_replaces_only_the_keys_it_sets() {
    let directory = root(
        "[processes]\njobs_memory_high = \"80%\"\n\
         [runtimes.labpc]\ncommand = [\"ssh\", \"labpc\", \"cookie\", \"runtime\", \"serve\"]\n\
         [runtimes.labpc.processes]\nsystemd_scopes = \"off\"\n\
         [runtimes.local.processes]\njobs_memory_high = \"infinity\"\n\
         [runtimes.laptop.processes]\njobs_memory_high = \"12G\"\n",
    );
    let loaded = load_from_user_root(Some(directory.path())).expect("loads");
    assert_eq!(
        loaded.processes("labpc").settings(),
        settings(SystemdScopes::Off, "80%")
    );
    // `infinity` lifts the top-level limit for one runtime.
    assert_eq!(
        loaded.processes("local").settings(),
        settings(SystemdScopes::Auto, "")
    );
    // A table without `command` holds a dial-in runtime's settings.
    assert_eq!(
        loaded.processes("laptop").settings(),
        settings(SystemdScopes::Auto, "12G")
    );
    assert_eq!(
        loaded.processes("unconfigured").settings(),
        settings(SystemdScopes::Auto, "80%")
    );
}

#[test]
fn a_limit_is_a_size_a_share_of_ram_or_infinity() {
    for valid in [
        "1", "512M", "100G", "2T", "64K", "80%", "12.5%", "100%", "infinity",
    ] {
        let directory = root(&format!("[processes]\njobs_memory_high = \"{valid}\"\n"));
        let loaded = load_from_user_root(Some(directory.path()))
            .unwrap_or_else(|error| panic!("{valid}: {error}"));
        assert_eq!(
            loaded.runtime.processes.jobs_memory_high.as_deref(),
            Some(valid)
        );
    }
    for invalid in [
        "", "0", "0G", "100g", "100GB", "1.5G", "-5G", "0%", "101%", "%", "lots",
    ] {
        let directory = root(&format!("[processes]\njobs_memory_high = \"{invalid}\"\n"));
        assert!(
            load_from_user_root(Some(directory.path())).is_err(),
            "{invalid}"
        );
        let directory = root(&format!(
            "[runtimes.local.processes]\njobs_memory_high = \"{invalid}\"\n"
        ));
        assert!(
            load_from_user_root(Some(directory.path())).is_err(),
            "runtime {invalid}"
        );
    }
}

#[test]
fn processes_is_strict() {
    for invalid in [
        "[processes]\nsystemd_scopes = \"always\"\n",
        "[processes]\nsystemd_scopes = true\n",
        "[processes]\njobs_memory_high = 100\n",
        "[processes]\nmemory_max = \"4G\"\n",
        "[runtimes.local.processes]\nsystemd_scopes = \"sometimes\"\n",
        "[runtimes.local.processes]\nslice = \"x.slice\"\n",
    ] {
        let directory = root(invalid);
        assert!(
            load_from_user_root(Some(directory.path())).is_err(),
            "{invalid}"
        );
    }
}
