//! `pandora alias` and how install, uninstall and cleanup keep aliases working.
//!
//! The same tests cover Windows (`bin\<alias>.exe` is Pandora itself) and Linux and macOS
//! (`bin/<alias>` is a symbolic link). Linux and macOS installs are still blocked by the
//! platform check in `src/apps/install.rs`, so there the tests stay ignored until it goes.

mod common;
use common::{app_manifest, sha256_hex, HttpServer, Sandbox};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;

/// A JDK-like zip whose `bin/java` prints its version and arguments: `java.cmd` on
/// Windows, an executable shell script on Linux and macOS.
fn jdk_zip(version: &str) -> Vec<u8> {
    let (name, body) = if cfg!(windows) {
        ("java.cmd", format!("@echo java {version} %*"))
    } else {
        ("java", format!("#!/bin/sh\necho java {version} \"$@\"\n"))
    };
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buffer);
        zip.start_file(
            format!("jdk-{version}/bin/{name}"),
            zip::write::SimpleFileOptions::default().unix_permissions(0o755),
        )
        .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    buffer.into_inner()
}

fn server(versions: &[&str]) -> HttpServer {
    let mut routes: Vec<(&str, Vec<u8>)> = Vec::new();
    for version in versions {
        let zip = jdk_zip(version);
        let file: &str = Box::leak(format!("/jdk-{version}.zip").into_boxed_str());
        let sum: &str = Box::leak(format!("/jdk-{version}.zip.sha256").into_boxed_str());
        routes.push((sum, sha256_hex(&zip).into_bytes()));
        routes.push((file, zip));
    }
    HttpServer::start(routes)
}

fn jdk(server: &HttpServer, version: &str) -> serde_json::Value {
    let mut manifest = app_manifest(
        Some(version),
        &format!("{}/jdk-{{{{ version }}}}.zip", server.url("")),
        Some("{{ url }}.sha256"),
    );
    manifest["provides"] = json!({ "java": "bin/java" });
    manifest
}

fn java(sandbox: &Sandbox) -> PathBuf {
    sandbox
        .data()
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" })
}

/// Whether the alias is still in `bin`. `exists()` follows links, so it would call a
/// dangling symbolic link gone.
fn linked(sandbox: &Sandbox) -> bool {
    std::fs::symlink_metadata(java(sandbox)).is_ok()
}

/// Runs the `java` alias from the sandbox's `bin`, like a shell would.
fn run_java(sandbox: &Sandbox) -> String {
    let output = sandbox
        .command_for(&java(sandbox))
        .arg("-version")
        .output()
        .expect("run the java alias");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[cfg_attr(not(windows), ignore = "Linux and macOS installs are not enabled yet")]
#[test]
fn aliases_follow_installs_and_fall_back_on_uninstall() {
    let server = server(&["17.0.12", "21.0.2"]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "temurin17", jdk(&server, "17.0.12"));
    sandbox.add_manifest("main", "temurin21", jdk(&server, "21.0.2"));

    // The first app providing `java` gets it.
    sandbox
        .run(&["install", "temurin17"])
        .success()
        .stdout_has("Alias 'java' now runs 'temurin17'.");
    assert_eq!(run_java(&sandbox), "java 17.0.12 -version");

    // A second provider leaves it alone and says how to switch.
    sandbox
        .run(&["install", "temurin21"])
        .success()
        .stdout_has("'java' stays on 'temurin17'; run 'pandora alias use java temurin21'");
    assert_eq!(run_java(&sandbox), "java 17.0.12 -version");

    sandbox
        .run(&["alias", "use", "java", "temurin21"])
        .success()
        .stdout_has("Alias 'java' now runs 'temurin21'.");
    assert_eq!(run_java(&sandbox), "java 21.0.2 -version");
    sandbox
        .run(&["alias", "list"])
        .success()
        .stdout_has("java -> temurin21");
    sandbox
        .run(&["alias", "list", "java"])
        .success()
        .stdout_has("* temurin21 21.0.2")
        .stdout_has("  temurin17 17.0.12");

    // Only apps that declare the alias can take it.
    sandbox
        .run(&["alias", "use", "javac", "temurin21"])
        .code(1)
        .stderr_has("app 'temurin21' does not provide alias 'javac'");
    sandbox
        .run(&["alias", "use", "java", "missing"])
        .code(1)
        .stderr_has("missing is not installed");

    // Uninstalling the active provider moves the alias to the other installed one.
    sandbox
        .run(&["uninstall", "temurin21"])
        .success()
        .stdout_has("Alias 'java' now runs 'temurin17 17.0.12'.");
    assert_eq!(run_java(&sandbox), "java 17.0.12 -version");

    // With no provider left, the alias goes away.
    sandbox
        .run(&["uninstall", "temurin17"])
        .success()
        .stdout_has("Removed alias 'java'; no other installed app provides it.");
    assert!(!linked(&sandbox));
    assert!(!sandbox.data().join("aliases.json").exists());
}

#[cfg_attr(not(windows), ignore = "Linux and macOS installs are not enabled yet")]
#[test]
fn a_pinned_version_survives_updates_and_cleanup() {
    let server = server(&["17.0.12", "17.0.13"]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "temurin17", jdk(&server, "17.0.12"));
    sandbox.run(&["install", "temurin17"]).success();
    sandbox.add_manifest("main", "temurin17", jdk(&server, "17.0.13"));
    sandbox.run(&["update", "temurin17"]).success();
    // Unpinned, the alias follows `current`.
    assert_eq!(run_java(&sandbox), "java 17.0.13 -version");

    sandbox
        .run(&["alias", "use", "java", "temurin17@17.0.12"])
        .success()
        .stdout_has("Alias 'java' now runs 'temurin17@17.0.12'.");
    assert_eq!(run_java(&sandbox), "java 17.0.12 -version");
    sandbox
        .run(&["cleanup", "temurin17"])
        .success()
        .stdout_lacks("Removed temurin17 17.0.12");
    assert!(sandbox.apps().join("temurin17").join("17.0.12").exists());
    assert_eq!(run_java(&sandbox), "java 17.0.12 -version");

    sandbox
        .run(&["alias", "rm", "java"])
        .success()
        .stdout_has("Removed alias 'java'.");
    assert!(!linked(&sandbox));
    sandbox
        .run(&["cleanup", "temurin17"])
        .success()
        .stdout_has("Removed temurin17 17.0.12");
}
