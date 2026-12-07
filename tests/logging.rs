//! `log-*` settings: colored console, plain-text log file.

mod common;
use common::Sandbox;
use serde_json::json;
use std::fs;

const ESC: char = '\u{1b}';

#[test]
fn log_file_is_plain_text_with_timestamps() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({
        "log-file": "logs/pandora.log",
        "log-color": "always",
        "log-file-level": "debug"
    }));
    let run = sandbox.run(&["--debug", "version"]);
    run.success();
    assert!(run.stderr.contains(ESC), "console should be colored\n{run}");

    let log = fs::read_to_string(sandbox.data().join("logs").join("pandora.log"))
        .expect("log file under the Pandora root");
    assert!(log.contains("DEBUG"), "{log}");
    assert!(log.contains("command=version phase=start"), "{log}");
    assert!(
        !log.contains(ESC),
        "log file must not contain ANSI escapes:\n{log}"
    );
    let first = log.lines().next().unwrap();
    assert!(
        first.len() > 20 && first.as_bytes()[4] == b'-' && first.contains('T'),
        "log lines start with an RFC 3339 timestamp: {first}"
    );
}

#[test]
fn color_never_and_no_color_disable_escapes() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "log-color": "never" }));
    let run = sandbox.run(&["--debug", "version"]);
    run.success().stderr_has("DEBUG");
    assert!(!run.stderr.contains(ESC));

    // Default `auto` with NO_COLOR (set by the harness) and a piped stderr.
    sandbox.write_config(json!({}));
    let run = sandbox.run(&["--debug", "version"]);
    assert!(!run.stderr.contains(ESC));
}

#[test]
fn levels_filter_console_output() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "log-level": "warn" }));
    let run = sandbox.run(&["version"]);
    run.success();
    assert!(!run.stderr.contains("DEBUG"));

    // --debug overrides the configured level; PANDORA_LOG overrides the config.
    sandbox
        .run(&["-d", "version"])
        .success()
        .stderr_has("DEBUG");
    let run: common::Run = sandbox
        .command()
        .env("PANDORA_LOG", "debug")
        .arg("version")
        .output()
        .unwrap()
        .into();
    run.success().stderr_has("DEBUG");
}

#[test]
fn invalid_settings_fall_back_to_defaults_with_a_warning() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "log-color": "rainbow" }));
    sandbox
        .run(&["version"])
        .success()
        .stderr_has("logging uses defaults");
}

#[test]
fn unwritable_log_file_does_not_break_commands() {
    let sandbox = Sandbox::new();
    // The log file path is an existing directory.
    fs::create_dir_all(sandbox.data().join("logs").join("pandora.log")).unwrap();
    sandbox.write_config(json!({ "log-file": "logs/pandora.log" }));
    sandbox
        .run(&["version"])
        .success()
        .stdout_has(env!("CARGO_PKG_VERSION"))
        .stderr_has("log file disabled");
}
