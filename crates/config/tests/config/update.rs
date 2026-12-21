use cookie_agent_config::load_from_user_root;

#[test]
fn daemon_update_checks_default_on_and_require_a_boolean() {
    let root = tempfile::tempdir().unwrap();
    let load = |text| {
        std::fs::write(root.path().join("config.toml"), text).unwrap();
        load_from_user_root(Some(root.path()))
    };
    assert!(load("").unwrap().runtime.update.check);
    assert!(
        !load("[update]\ncheck = false")
            .unwrap()
            .runtime
            .update
            .check
    );
    for bad in [
        "update = [false]",
        "update.check = 0",
        "update.checks = false",
    ] {
        assert!(load(bad).is_err());
    }
}
