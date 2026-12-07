//! `pandora cat`, `depends`, `search` and `validate`.

mod common;
use common::{write, Sandbox, HOSTILE_NAMES};
use serde_json::json;

fn sandbox_with_repos() -> Sandbox {
    let sandbox = Sandbox::new();
    sandbox.add_manifest(
        "main",
        "git",
        json!({ "version": "2.45.0", "description": "Version control", "depends": "7zip" }),
    );
    sandbox.add_manifest(
        "main",
        "7zip",
        json!({ "version": "24.08", "description": "Archiver" }),
    );
    sandbox.add_manifest(
        "extras",
        "editor",
        json!({ "version": "1.0", "description": "Editor", "depends": ["git", "7zip"] }),
    );
    sandbox
}

#[test]
fn cat_prints_the_manifest() {
    let sandbox = sandbox_with_repos();
    let run = sandbox.run(&["cat", "git"]);
    run.success();
    let manifest: serde_json::Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(manifest["version"], json!("2.45.0"));
    sandbox
        .run(&["cat", "extras/editor"])
        .success()
        .stdout_has("\"Editor\"");
    sandbox
        .run(&["cat", "main/editor"])
        .code(1)
        .stderr_has("could not find manifest");
    sandbox.run(&["cat", "nothing"]).code(1);
}

#[test]
fn cat_reports_broken_manifests() {
    let sandbox = Sandbox::new();
    write(
        &sandbox.repos().join("main/manifests/broken.json"),
        "{ nope",
    );
    sandbox
        .run(&["cat", "broken"])
        .code(1)
        .stderr_has("invalid JSON");
}

#[test]
fn depends_lists_direct_dependencies() {
    let sandbox = sandbox_with_repos();
    sandbox
        .run(&["depends", "git"])
        .success()
        .stdout_has("7zip");
    let run = sandbox.run(&["depends", "extras/editor"]);
    run.success();
    assert_eq!(run.stdout.lines().collect::<Vec<_>>(), ["git", "7zip"]);
    sandbox
        .run(&["depends", "7zip"])
        .success()
        .stdout_has("No direct dependencies.");

    sandbox.add_manifest("main", "odd", json!({ "version": "1", "depends": 5 }));
    sandbox
        .run(&["depends", "odd"])
        .code(1)
        .stderr_has("must be a string or array");
}

#[test]
fn search_filters_by_pattern() {
    let sandbox = sandbox_with_repos();
    let run = sandbox.run(&["search"]);
    run.success()
        .stdout_has("main/git")
        .stdout_has("main/7zip")
        .stdout_has("extras/editor");
    let run = sandbox.run(&["search", "^g"]);
    run.success().stdout_has("main/git").stdout_lacks("7zip");
    sandbox
        .run(&["search", "zzz"])
        .success()
        .stdout_has("No matching manifests found.");
    sandbox
        .run(&["search", "(unclosed"])
        .code(2)
        .stderr_has("invalid query pattern");
}

#[test]
fn search_without_repos_reports_the_problem() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["search"])
        .code(1)
        .stderr_has("could not read");
}

#[test]
fn lookups_reject_hostile_names() {
    let sandbox = sandbox_with_repos();
    // A JSON file outside the repositories that traversal would reach.
    write(&sandbox.data().join("secret.json"), r#"{ "secret": true }"#);
    write(&sandbox.root.join("secret.json"), r#"{ "secret": true }"#);
    for name in
        HOSTILE_NAMES
            .iter()
            .copied()
            .chain(["../secret", "main/../../secret", "../../secret"])
    {
        for command in ["cat", "depends"] {
            let run = sandbox.run(&[command, name]);
            assert_ne!(run.code, 0, "{command} {name:?} succeeded\n{run}");
            assert!(
                !run.stdout.contains("secret"),
                "{command} {name:?} leaked\n{run}"
            );
        }
    }
}

#[test]
fn validate_accepts_valid_and_rejects_invalid_manifests() {
    let sandbox = Sandbox::new();
    for index in 0..4 {
        let sample =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("sample{index}.json"));
        sandbox
            .run(&["validate", &sample.to_string_lossy()])
            .success()
            .stdout_has("is a valid manifest");
    }
    let valid = sandbox.root.join("valid.json");
    write(
        &valid,
        &common::app_manifest(
            Some("1.0.0"),
            "https://example.invalid/app-{{ version }}-{{ platform }}-{{ arch }}.zip",
            Some("{{ url }}.sha256"),
        )
        .to_string(),
    );
    sandbox
        .run(&["validate", &valid.to_string_lossy()])
        .success()
        .stdout_has("is a valid manifest");

    let invalid = sandbox.root.join("invalid.json");
    write(
        &invalid,
        &json!({ "version": 5, "bogus": true }).to_string(),
    );
    sandbox
        .run(&["validate", &invalid.to_string_lossy()])
        .code(1)
        .stderr_has("schema:");

    let bad_template = sandbox.root.join("bad-template.json");
    write(
        &bad_template,
        &common::app_manifest(Some("1"), "https://example.invalid/{{ secret }}", None).to_string(),
    );
    sandbox
        .run(&["validate", &bad_template.to_string_lossy()])
        .code(1)
        .stderr_has("unknown variable 'secret'");

    let broken = sandbox.root.join("broken.json");
    write(&broken, "{");
    sandbox
        .run(&["validate", &broken.to_string_lossy()])
        .code(1)
        .stderr_has("invalid JSON");
    sandbox
        .run(&["validate", "does-not-exist.json"])
        .code(1)
        .stderr_has("could not read");
}
