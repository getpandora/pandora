//! Top-level CLI behaviour: help, version, unknown and not-yet-ported commands.

mod common;
use common::Sandbox;

#[test]
fn help_lists_commands() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&[])
        .success()
        .stdout_has("Usage:")
        .stdout_has("install");
    sandbox.run(&["--help"]).success().stdout_has("Commands:");
}

#[test]
fn version_prints_package_version() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["version"])
        .success()
        .stdout_has(env!("CARGO_PKG_VERSION"));
    sandbox
        .run(&["--version"])
        .success()
        .stdout_has(env!("CARGO_PKG_VERSION"));
}

#[test]
fn version_refuses_dry_run() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["version", "--dry-run"])
        .code(2)
        .stderr_has("does not support --dry-run");
}

#[test]
fn unknown_command_is_a_usage_error() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["definitely-not-a-command"]);
    run.code(2);
}

#[test]
fn unported_commands_fail_without_side_effects() {
    let sandbox = Sandbox::new();
    let before = sandbox.snapshot();
    for args in [
        vec!["checkup"],
        vec!["create", "https://example.invalid/app.zip"],
        vec!["export"],
        vec!["lock", "app"],
        vec!["home", "app"],
        vec!["import", "apps.json"],
        vec!["info", "app"],
        vec!["reset", "app"],
        vec!["shim"],
        vec!["status"],
        vec!["unlock", "app"],
        vec!["virustotal", "app"],
        vec!["which", "app"],
    ] {
        sandbox
            .run(&args)
            .code(1)
            .stderr_has("is not available in the Rust runtime yet");
    }
    assert_eq!(
        sandbox.snapshot(),
        before,
        "unported commands changed files"
    );
}

#[test]
fn commands_never_touch_files_outside_the_sandbox_roots() {
    // Every read-only command must work against an empty, uninitialised sandbox.
    let sandbox = Sandbox::new();
    let before = sandbox.snapshot();
    for args in [
        vec!["list"],
        vec!["repo", "list"],
        vec!["repo", "known"],
        vec!["cache"],
        vec!["cache", "show"],
        vec!["config"],
    ] {
        sandbox.run(&args).success();
    }
    assert_eq!(sandbox.snapshot(), before);
}
