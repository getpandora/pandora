//! `pandora config` and `pandora self config`.

mod common;
use common::Sandbox;
use serde_json::json;

#[test]
fn set_get_list_and_remove_values() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["config", "download-concurrency", "5"])
        .success();
    sandbox.run(&["config", "aria2-enabled", "true"]).success();
    sandbox.run(&["config", "proxy", "none"]).success();

    let config = sandbox.read_config();
    assert_eq!(
        config["download-concurrency"],
        json!(5),
        "numbers are typed"
    );
    assert_eq!(config["aria2-enabled"], json!(true), "booleans are typed");
    assert_eq!(config["proxy"], json!("none"));

    sandbox
        .run(&["config", "download-concurrency"])
        .success()
        .stdout_has("5");
    sandbox
        .run(&["config"])
        .success()
        .stdout_has("download-concurrency: 5")
        .stdout_has("proxy: none");

    sandbox
        .run(&["config", "rm", "proxy"])
        .success()
        .stdout_has("Removed 'proxy'");
    assert!(sandbox.read_config().get("proxy").is_none());

    sandbox.run(&["config", "aria2-enabled", "null"]).success();
    assert!(sandbox.read_config().get("aria2-enabled").is_none());
}

#[test]
fn missing_values_are_reported() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["config", "nothing-here"])
        .code(1)
        .stderr_has("no value is set");
    sandbox
        .run(&["config", "rm", "nothing-here"])
        .code(1)
        .stderr_has("no value is set");
    sandbox
        .run(&["config"])
        .success()
        .stdout_has("No configuration values are set.");
}

#[test]
fn hostile_keys_are_rejected() {
    let sandbox = Sandbox::new();
    for key in ["../x", "a b", "a=b", "$(whoami)", "_leading", "a/b", "a\\b"] {
        let run = sandbox.run(&["config", key, "value"]);
        assert_ne!(run.code, 0, "key {key:?} was accepted\n{run}");
    }
    assert!(
        !sandbox.config_file().exists(),
        "rejected keys must not create the config file"
    );
}

#[test]
fn out_of_range_settings_are_rejected_and_not_saved() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "download-concurrency": 3 }));
    for (key, value) in [
        ("download-concurrency", "0"),
        ("download-concurrency", "65"),
        ("download-concurrency", "many"),
        ("install-failure-limit", "0"),
        ("install-failure-limit", "1001"),
        ("log-level", "=["),
        ("log-color", "rainbow"),
        ("log-rotation", "weekly"),
        ("root_path", ""),
        ("self-update-repository", ""),
    ] {
        sandbox
            .run(&["config", key, value])
            .code(1)
            .stderr_has("config");
    }
    assert_eq!(sandbox.read_config(), json!({ "download-concurrency": 3 }));
}

#[test]
fn dry_run_changes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "proxy": "none" }));
    let before = sandbox.snapshot();
    sandbox
        .run(&["config", "download-concurrency", "8", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would set 'download-concurrency' to 8");
    sandbox
        .run(&["config", "rm", "proxy", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would remove");
    sandbox
        .run(&["config", "proxy", "null", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would remove");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn invalid_config_file_is_reported_not_overwritten() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.config_file(), "{ not json").unwrap();
    sandbox
        .run(&["config", "proxy", "none"])
        .code(1)
        .stderr_has("invalid JSON");
    assert_eq!(
        std::fs::read_to_string(sandbox.config_file()).unwrap(),
        "{ not json",
        "a broken config must never be replaced"
    );

    std::fs::write(sandbox.config_file(), "[1, 2]").unwrap();
    sandbox
        .run(&["config"])
        .code(1)
        .stderr_has("must contain a JSON object");
}

#[test]
fn self_config_is_scoped_to_self_keys() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "proxy": "none" }));
    sandbox
        .run(&["self", "config", "update-repository", "owner/repo"])
        .success();
    let config = sandbox.read_config();
    assert_eq!(config["self-update-repository"], json!("owner/repo"));
    assert_eq!(config["proxy"], json!("none"));

    sandbox
        .run(&["self", "config"])
        .success()
        .stdout_has("update-repository: owner/repo")
        .stdout_lacks("proxy");
    // A regular key is invisible through `self config` and cannot be removed by it.
    sandbox
        .run(&["self", "config", "rm", "proxy"])
        .code(1)
        .stderr_has("no value is set");
    assert_eq!(sandbox.read_config()["proxy"], json!("none"));

    sandbox
        .run(&["self", "config", "rm", "update-repository"])
        .success();
    assert!(sandbox
        .read_config()
        .get("self-update-repository")
        .is_none());
}
