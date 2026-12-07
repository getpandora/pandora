//! `pandora install`, `update` and `check`.
//!
//! Installs download, verify, extract, run the manifest scripts, write install.json and
//! switch `current`, and put everything back when a step fails. The same tests cover
//! Windows, Linux and macOS; the last two stay ignored while their installs are blocked.

mod common;
use common::{app_manifest, file_names, sha256_hex, HttpServer, Sandbox, HOSTILE_NAMES};
use serde_json::json;
use std::fs;

const PAYLOAD: &[u8] = b"install payload\n";

fn routes() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("/app.zip", PAYLOAD.to_vec()),
        ("/app.zip.sha256", sha256_hex(PAYLOAD).into_bytes()),
    ]
}

fn manifest(server: &HttpServer, version: &str) -> serde_json::Value {
    let mut manifest = app_manifest(
        Some(version),
        &server.url("/app.zip"),
        Some("{{ url }}.sha256"),
    );
    manifest["scripts"] = json!({ "pre_install": "echo pre", "post_install": "echo post" });
    manifest["notes"] = json!("Thanks for installing");
    manifest
}

#[test]
fn install_validates_arguments() {
    let sandbox = Sandbox::new();
    sandbox.run(&["install"]).code(2).stderr_has("Usage:");
    sandbox
        .run(&["install", "*"])
        .code(2)
        .stderr_has("'*' is not supported");
    for name in ["pandora", "main/pandora", "PANDORA"] {
        sandbox
            .run(&["install", name])
            .code(2)
            .stderr_has("installs itself with 'pandora init'");
    }
    for name in HOSTILE_NAMES {
        let run = sandbox.run(&["install", name]);
        assert_ne!(run.code, 0, "install {name:?} succeeded\n{run}");
    }
    assert!(!sandbox.apps().exists());
}

#[test]
fn install_refuses_unknown_and_already_installed_apps() {
    let server = HttpServer::start(routes());
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "tool", manifest(&server, "1.0"));
    sandbox.install_fake_app("tool", "1.0", Some("main"), None);
    sandbox
        .run(&["install", "tool"])
        .code(1)
        .stdout_has("already installed");
    sandbox
        .run(&["install", "nothing"])
        .code(1)
        .stdout_has("could not find manifest");
    assert!(server.requests().is_empty());
}

// Linux and macOS installs are still blocked by the platform check in `src/apps/install.rs`.
// These tests are ready for them: once that check goes, run them with `--include-ignored`
// and drop the `ignore` attributes.

/// Shell manifest scripts run with on this platform.
fn shell() -> &'static str {
    if cfg!(windows) {
        "cmd.exe"
    } else if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/bash"
    }
}

/// Where a release puts its program, and what that program prints.
#[cfg(windows)]
const PROGRAM: &str = "bin/tool.cmd";
#[cfg(not(windows))]
const PROGRAM: &str = "bin/tool";

fn program_body(version: &str) -> String {
    if cfg!(windows) {
        format!("@echo tool {version}")
    } else {
        format!("#!/bin/sh\necho tool {version}\n")
    }
}

/// Scripts that leave `pre.txt` and `post.txt` in the version folder.
fn recording_scripts() -> serde_json::Value {
    if cfg!(windows) {
        json!({
            "pre_install": r#"echo pre %version%> "%dir%\pre.txt""#,
            "post_install": r#"echo post %repo%> "%dir%\post.txt""#
        })
    } else {
        json!({
            "pre_install": r#"echo "pre $version" > "$dir/pre.txt""#,
            "post_install": r#"echo "post $repo" > "$dir/post.txt""#
        })
    }
}

fn failing_scripts() -> serde_json::Value {
    json!({ "post_install": if cfg!(windows) { "exit /b 3" } else { "exit 3" } })
}

/// Runs an installed program and returns what it printed.
fn run_program(path: &std::path::Path) -> String {
    let output = std::process::Command::new(path)
        .output()
        .unwrap_or_else(|error| panic!("run {}: {error}", path.display()));
    assert!(output.status.success(), "{} failed", path.display());
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[cfg_attr(not(windows), ignore = "Linux and macOS installs are not enabled yet")]
#[test]
fn install_dry_run_shows_the_plan_without_changes() {
    let server = HttpServer::start(routes());
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "tool", manifest(&server, "1.0"));
    let before = sandbox.snapshot();
    sandbox
        .run(&["install", "main/tool", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would download 1 artifact(s), then install tool 1.0")
        .stdout_has("pre_install, post_install")
        .stdout_has(shell());
    assert!(server.requests().is_empty());
    assert_eq!(sandbox.snapshot(), before);
}

/// A zip with everything in one top folder, as most releases ship. On Linux and macOS the
/// program carries the executable bit, which extraction must keep.
fn release_zip(version: &str) -> Vec<u8> {
    use std::io::Write;
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(
            format!("tool-{version}/{PROGRAM}"),
            options.unix_permissions(0o755),
        )
        .unwrap();
        zip.write_all(program_body(version).as_bytes()).unwrap();
        zip.start_file(
            format!("tool-{version}/README"),
            options.unix_permissions(0o644),
        )
        .unwrap();
        zip.write_all(b"readme").unwrap();
        zip.finish().unwrap();
    }
    buffer.into_inner()
}

/// Serves `/tool-<version>.zip` and its checksum for each version.
fn release_server(versions: &[&str]) -> HttpServer {
    let mut routes = Vec::new();
    for version in versions {
        let zip = release_zip(version);
        routes.push((
            format!("/tool-{version}.zip.sha256"),
            sha256_hex(&zip).into_bytes(),
        ));
        routes.push((format!("/tool-{version}.zip"), zip));
    }
    let routes: Vec<(&str, Vec<u8>)> = routes
        .iter()
        .map(|(path, body)| {
            (
                Box::leak(path.clone().into_boxed_str()) as &str,
                body.clone(),
            )
        })
        .collect();
    HttpServer::start(routes)
}

fn release_manifest(
    server: &HttpServer,
    version: &str,
    scripts: serde_json::Value,
) -> serde_json::Value {
    let mut manifest = app_manifest(
        Some(version),
        &format!("{}/tool-{{{{ version }}}}.zip", server.url("")),
        Some("{{ url }}.sha256"),
    );
    manifest["scripts"] = scripts;
    manifest["notes"] = json!("Thanks for installing");
    manifest
}

#[cfg_attr(not(windows), ignore = "Linux and macOS installs are not enabled yet")]
#[test]
fn install_extracts_runs_scripts_and_switches_current() {
    let server = release_server(&["1.0", "2.0"]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest(
        "main",
        "tool",
        release_manifest(&server, "1.0", recording_scripts()),
    );
    sandbox
        .run(&["install", "tool"])
        .success()
        .stdout_has("✅ tool Done")
        .stdout_has("Thanks for installing");

    let app = sandbox.apps().join("tool");
    let v1 = app.join("1.0");
    // The single top folder `tool-1.0/` is unwrapped, and the program still runs.
    assert_eq!(
        fs::read_to_string(v1.join(PROGRAM)).unwrap(),
        program_body("1.0")
    );
    assert_eq!(run_program(&v1.join(PROGRAM)), "tool 1.0");
    assert!(v1.join("README").is_file());
    assert_eq!(
        fs::read_to_string(v1.join("pre.txt")).unwrap().trim(),
        "pre 1.0"
    );
    assert_eq!(
        fs::read_to_string(v1.join("post.txt")).unwrap().trim(),
        "post main"
    );
    let info: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(v1.join("install.json")).unwrap()).unwrap();
    assert_eq!(info["repo"], "main");
    assert!(v1.join("manifest.json").is_file());
    assert_eq!(
        common::dunce(fs::canonicalize(app.join("current")).unwrap()),
        common::dunce(fs::canonicalize(&v1).unwrap())
    );
    sandbox
        .run(&["list"])
        .success()
        .stdout_has("tool")
        .stdout_has("1.0");

    // Update: the new version becomes current, the old one stays for `cleanup`.
    sandbox.add_manifest(
        "main",
        "tool",
        release_manifest(&server, "2.0", recording_scripts()),
    );
    sandbox
        .run(&["update", "tool"])
        .success()
        .stdout_has("✅ tool Done");
    let v2 = app.join("2.0");
    assert_eq!(run_program(&app.join("current").join(PROGRAM)), "tool 2.0");
    assert_eq!(
        common::dunce(fs::canonicalize(app.join("current")).unwrap()),
        common::dunce(fs::canonicalize(&v2).unwrap())
    );
    assert!(v1.exists());
    assert_eq!(
        file_names(&sandbox.cache())
            .iter()
            .filter(|name| name.starts_with("tool#"))
            .count(),
        2
    );
}

#[cfg_attr(not(windows), ignore = "Linux and macOS installs are not enabled yet")]
#[test]
fn failed_scripts_roll_the_install_back() {
    let server = release_server(&["1.0", "2.0"]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest(
        "main",
        "tool",
        release_manifest(&server, "1.0", failing_scripts()),
    );
    sandbox
        .run(&["install", "tool"])
        .code(1)
        .stdout_has("post_install");
    assert!(
        !sandbox.apps().join("tool").exists(),
        "a failed install must not leave an app directory"
    );

    // A failed update puts the previous version back as current.
    sandbox.add_manifest("main", "tool", release_manifest(&server, "1.0", json!({})));
    sandbox.run(&["install", "tool"]).success();
    sandbox.add_manifest(
        "main",
        "tool",
        release_manifest(&server, "2.0", failing_scripts()),
    );
    sandbox.run(&["update", "tool"]).code(1);
    let app = sandbox.apps().join("tool");
    assert!(!app.join("2.0").exists());
    assert_eq!(
        common::dunce(fs::canonicalize(app.join("current")).unwrap()),
        common::dunce(fs::canonicalize(app.join("1.0")).unwrap())
    );
}

/// Guards the platform check itself; delete this test together with that check.
#[cfg(not(windows))]
#[test]
fn install_reports_unimplemented_platform_actions() {
    let server = HttpServer::start(routes());
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "tool", manifest(&server, "1.0"));
    sandbox
        .run(&["install", "tool"])
        .code(1)
        .stdout_has("install actions are not implemented yet");
    assert!(server.requests().is_empty());
    assert!(!sandbox.apps().join("tool").exists());
}

#[test]
fn install_stops_at_the_failure_limit() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "install-failure-limit": 2 }));
    let run = sandbox.run(&["install", "one", "two", "three", "four"]);
    run.code(1)
        .stdout_has("cancelled after reaching the failure limit");
    assert!(
        !run.stdout.contains("🛑 four could not find"),
        "kept going after the limit\n{run}"
    );
}

#[test]
fn invalid_queue_settings_block_install_and_update() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "download-concurrency": 0 }));
    sandbox
        .run(&["install", "tool"])
        .code(2)
        .stderr_has("download-concurrency");
    sandbox.install_fake_app("tool", "1.0", None, None);
    sandbox
        .run(&["update", "tool"])
        .code(2)
        .stderr_has("download-concurrency");
}

#[test]
fn update_refuses_pandora_and_hostile_names() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["update", "pandora"])
        .code(2)
        .stderr_has("pandora self update");
    for name in HOSTILE_NAMES {
        let run = sandbox.run(&["update", name]);
        assert_ne!(run.code, 0, "update {name:?} succeeded\n{run}");
    }
}

#[test]
fn update_skips_up_to_date_apps_and_cleans_their_cache() {
    let server = HttpServer::start(routes());
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "tool", manifest(&server, "1.0"));
    sandbox.install_fake_app("tool", "1.0", Some("main"), None);
    sandbox.install_fake_app("tool", "0.9", Some("main"), None);
    common::set_current(&sandbox.apps().join("tool"), "1.0");
    fs::write(sandbox.cache().join("tool#0.9#old"), "old").unwrap();
    fs::write(sandbox.cache().join("other#1.0#keep"), "keep").unwrap();

    let before = sandbox.snapshot();
    sandbox
        .run(&["update", "tool", "-c", "-C", "--dry-run"])
        .success()
        .stdout_has("already up to date")
        .stdout_has("DRY-RUN: would remove tool 0.9")
        .stdout_has("DRY-RUN: would remove cached artifact tool#0.9#old");
    assert_eq!(sandbox.snapshot(), before);

    sandbox
        .run(&["update", "tool", "--cleanup", "--rm-cache"])
        .success()
        .stdout_has("already up to date");
    assert_eq!(file_names(&sandbox.apps().join("tool")), ["1.0", "current"]);
    assert_eq!(file_names(&sandbox.cache()), ["other#1.0#keep"]);
    assert!(server.requests().is_empty());
}

#[test]
fn update_all_runs_self_update_first_and_skips_pandora() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app("pandora", "0.0.1", None, None);
    let run = sandbox.run(&["update"]);
    run.success().stdout_has("Pandora self update skipped");
    sandbox.run(&["update", "*"]).success();
    assert!(sandbox.apps().join("pandora").join("current").exists());
}

#[test]
fn update_reports_missing_apps() {
    let sandbox = Sandbox::new();
    sandbox.add_manifest(
        "main",
        "tool",
        app_manifest(Some("1.0"), "https://example.invalid/a.zip", None),
    );
    sandbox
        .run(&["update", "tool"])
        .code(1)
        .stdout_has("is not installed");
}

#[test]
fn check_lists_outdated_apps_from_their_repo() {
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "tool", json!({ "version": "2.0" }));
    sandbox.add_manifest("extras", "tool", json!({ "version": "9.9" }));
    sandbox.add_manifest("main", "fresh", json!({ "version": "1.0" }));
    sandbox.install_fake_app("tool", "1.0", Some("main"), None);
    sandbox.install_fake_app("fresh", "1.0", Some("main"), None);

    let run = sandbox.run(&["check"]);
    run.success()
        .stdout_has("Pandora self check skipped")
        .stdout_has("tool")
        .stdout_has("2.0")
        .stdout_has("main/tool")
        .stdout_lacks("9.9")
        .stdout_lacks("fresh");

    sandbox
        .run(&["check", "fresh"])
        .success()
        .stdout_has("All checked apps are up to date.");
    sandbox
        .run(&["check", "missing"])
        .code(1)
        .stderr_has("has no current version");
    sandbox
        .run(&["check", "../x"])
        .code(2)
        .stderr_has("invalid app name");
}
