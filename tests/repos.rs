//! `pandora repo`: using repositories (list, known, register, sync, rm) with local git
//! remotes, and maintaining them (init, add, update, check).

mod common;
use common::{app_manifest, file_names, write, GitRemote, HttpServer, Run, Sandbox, HOSTILE_NAMES};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const DETAILS: &str = r#"{ "name": "tools", "description": "Test tools" }"#;

fn hello() -> String {
    app_manifest(Some("1.0"), "https://example.invalid/hello.zip", None).to_string()
}

/// A remote with `repo.json` and one manifest.
fn remote_repo(sandbox: &Sandbox, dir: &str) -> GitRemote {
    let remote = GitRemote::new(sandbox.root.join("remote").join(dir));
    remote.commit_file("repo.json", DETAILS, "details");
    remote.commit_file("manifests/hello.json", &hello(), "add hello");
    remote
}

/// Runs a maintainer command with a commit identity.
fn maintain(sandbox: &Sandbox, args: &[&str]) -> Run {
    sandbox
        .command()
        .env("PANDORA_GIT_NAME", "Maintainer")
        .env("PANDORA_GIT_EMAIL", "maintainer@pandora.invalid")
        .args(args)
        .output()
        .unwrap()
        .into()
}

fn commit_messages(root: &Path) -> Vec<String> {
    let repo = git2::Repository::open(root).unwrap();
    let mut walk = repo.revwalk().unwrap();
    walk.push_head().unwrap();
    walk.map(|id| {
        repo.find_commit(id.unwrap())
            .unwrap()
            .summary()
            .unwrap()
            .unwrap()
            .to_string()
    })
    .collect()
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

// ------------------------------------------------------------------ using repositories

#[test]
fn known_lists_repositories_from_repos_json() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["repo", "known"]);
    run.success().stdout_has("main").stdout_has("extras");
    let known: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(include_str!("../repos.json")).unwrap();
    assert_eq!(run.stdout.lines().count(), known.len());
}

#[test]
fn register_uses_the_name_from_repo_json() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["repo", "list"])
        .success()
        .stdout_has("No repositories are registered.");

    let remote = remote_repo(&sandbox, "some-dir");
    sandbox
        .run(&["repo", "register", &remote.url()])
        .success()
        .stdout_has("Registered repository 'tools'");
    assert!(sandbox.repos().join("tools/manifests/hello.json").is_file());
    assert_eq!(
        file_names(&sandbox.repos()),
        ["tools"],
        "no staging leftovers"
    );
    sandbox.run(&["repo", "ls"]).success().stdout_has("tools");
    sandbox
        .run(&["search", "hello"])
        .success()
        .stdout_has("tools/hello");

    sandbox
        .run(&["repo", "register", &remote.url()])
        .code(1)
        .stderr_has("already registered");
}

#[test]
fn register_refuses_repositories_without_details_or_manifests() {
    let sandbox = Sandbox::new();
    let no_details = GitRemote::new(sandbox.root.join("remote/no-details"));
    no_details.commit_file("manifests/hello.json", &hello(), "add hello");
    let no_manifests = GitRemote::new(sandbox.root.join("remote/no-manifests"));
    no_manifests.commit_file("repo.json", DETAILS, "details");
    let bad_name = GitRemote::new(sandbox.root.join("remote/bad-name"));
    bad_name.commit_file("repo.json", r#"{ "name": "../outside" }"#, "details");
    bad_name.commit_file("manifests/hello.json", &hello(), "add hello");
    let scoop_bucket = GitRemote::new(sandbox.root.join("remote/scoop"));
    scoop_bucket.commit_file("bucket/hello.json", r#"{ "version": "1" }"#, "add hello");

    for (remote, message) in [
        (&no_details, "has no repo.json"),
        (&no_manifests, "has no manifests"),
        (&bad_name, "invalid name"),
        (&scoop_bucket, "has no repo.json"),
    ] {
        sandbox
            .run(&["repo", "register", &remote.url()])
            .code(1)
            .stderr_has("refusing")
            .stderr_has(message);
    }
    let missing = sandbox.root.join("remote").join("missing");
    sandbox
        .run(&["repo", "register", &path_arg(&missing)])
        .code(1)
        .stderr_has("unable to clone");
    assert!(
        file_names(&sandbox.repos()).is_empty(),
        "refused repositories must not be kept: {:?}",
        file_names(&sandbox.repos())
    );
    assert!(!sandbox.data().join("outside").exists());
}

#[test]
fn register_rejects_unknown_and_hostile_names() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["repo", "register", "not-a-known-repo"])
        .code(2)
        .stderr_has("not a known repository");
    let before = sandbox.snapshot();
    for name in HOSTILE_NAMES
        .iter()
        .filter(|name| !Path::new(name).is_absolute())
    {
        let run = sandbox.run(&["repo", "register", name]);
        assert_ne!(run.code, 0, "repo register {name:?} succeeded\n{run}");
    }
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn register_dry_run_changes_nothing() {
    let sandbox = Sandbox::new();
    let before = sandbox.snapshot();
    sandbox
        .run(&["repo", "register", "main", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would register the repository at 'https://");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn sync_fast_forwards_from_the_remote() {
    let sandbox = Sandbox::new();
    let remote = remote_repo(&sandbox, "tools");
    sandbox.run(&["repo", "register", &remote.url()]).success();
    sandbox
        .run(&["repo", "sync", "tools"])
        .success()
        .stdout_has("already up to date");

    remote.commit_file("manifests/world.json", &hello(), "add world");
    let before = sandbox.snapshot();
    sandbox
        .run(&["repo", "sync", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would sync repository 'tools'");
    assert_eq!(sandbox.snapshot(), before);

    sandbox
        .run(&["repo", "sync"])
        .success()
        .stdout_has("Synced repository 'tools'");
    assert!(sandbox.repos().join("tools/manifests/world.json").is_file());
}

#[test]
fn sync_refuses_to_discard_local_commits() {
    let sandbox = Sandbox::new();
    let remote = remote_repo(&sandbox, "tools");
    sandbox.run(&["repo", "register", &remote.url()]).success();

    let local = GitRemote::new(sandbox.repos().join("tools"));
    local.commit_file("manifests/local.json", &hello(), "local change");
    remote.commit_file("manifests/remote.json", &hello(), "remote change");
    sandbox
        .run(&["repo", "sync", "tools"])
        .code(1)
        .stderr_has("diverged");
    assert!(sandbox.repos().join("tools/manifests/local.json").is_file());
}

#[test]
fn sync_and_remove_reject_missing_and_hostile_names() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["repo", "sync", "nothing"])
        .code(1)
        .stderr_has("is not registered");
    sandbox
        .run(&["repo", "sync"])
        .success()
        .stdout_has("No repositories are registered.");

    let victim = sandbox.data().join("outside");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "keep").unwrap();
    for name in HOSTILE_NAMES.iter().filter(|name| !name.is_empty()) {
        for operation in ["sync", "rm"] {
            let run = sandbox.run(&["repo", operation, name]);
            assert_ne!(run.code, 0, "repo {operation} {name:?} succeeded\n{run}");
        }
    }
    assert!(victim.join("keep.txt").is_file(), "traversal removed files");
}

#[test]
fn remove_deletes_only_the_named_repository() {
    let sandbox = Sandbox::new();
    sandbox.add_manifest("one", "a", json!({ "version": "1" }));
    sandbox.add_manifest("two", "b", json!({ "version": "1" }));

    let before = sandbox.snapshot();
    sandbox
        .run(&["repo", "rm", "one", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would remove repository 'one'");
    sandbox
        .run(&["repo", "rm", "ghost"])
        .code(1)
        .stderr_has("is not registered");
    assert_eq!(sandbox.snapshot(), before);

    sandbox.run(&["repo", "rm", "one"]).success();
    assert!(!sandbox.repos().join("one").exists());
    assert!(sandbox.repos().join("two/manifests/b.json").is_file());
}

#[test]
fn repo_without_operation_prints_usage_and_hides_update() {
    let sandbox = Sandbox::new();
    sandbox.run(&["repo"]).code(2).stderr_has("Usage:");
    let help = sandbox.run(&["repo", "--help"]);
    help.success()
        .stdout_has("register")
        .stdout_has("check")
        .stdout_lacks("\n  update");
}

// ------------------------------------------------------------------ maintaining repositories

fn init_repo(sandbox: &Sandbox) -> PathBuf {
    let root = sandbox.root.join("my-repo");
    maintain(sandbox, &["repo", "init", &path_arg(&root)])
        .success()
        .stdout_has("Initialized repository 'my-repo'");
    root
}

#[test]
fn init_creates_details_manifests_workflow_and_a_commit() {
    let sandbox = Sandbox::new();
    let root = init_repo(&sandbox);
    let details: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("repo.json")).unwrap()).unwrap();
    assert_eq!(details["name"], json!("my-repo"));
    assert!(root.join("manifests").is_dir());
    let workflow = fs::read_to_string(root.join(".github/workflows/update.yml")).unwrap();
    assert!(workflow.contains("cron: \"*/30 * * * *\""));
    assert!(workflow.contains("pandora repo update --push"));
    assert!(
        !workflow.contains("git push"),
        "the workflow uses git2, not the git CLI"
    );
    assert_eq!(commit_messages(&root), ["chore: initialize repository"]);

    maintain(&sandbox, &["repo", "init", &path_arg(&root)])
        .code(1)
        .stderr_has("already has repo.json");
}

#[test]
fn init_without_git_and_dry_run() {
    let sandbox = Sandbox::new();
    let plain = sandbox.root.join("plain");
    sandbox
        .run(&[
            "repo",
            "init",
            &path_arg(&plain),
            "-G",
            "--name",
            "plain-repo",
        ])
        .success();
    assert!(plain.join("repo.json").is_file());
    assert!(!plain.join(".git").exists());

    let before = sandbox.snapshot();
    maintain(
        &sandbox,
        &[
            "repo",
            "init",
            &path_arg(&sandbox.root.join("later")),
            "--dry-run",
        ],
    )
    .success()
    .stdout_has("DRY-RUN: would create")
    .stdout_has("chore: initialize repository");
    assert_eq!(sandbox.snapshot(), before);

    sandbox
        .run(&[
            "repo",
            "init",
            &path_arg(&sandbox.root.join("x")),
            "--name",
            "../evil",
            "-G",
        ])
        .code(2)
        .stderr_has("not a valid repository name");
    assert!(!sandbox.root.join("x").exists());
}

#[test]
fn add_validates_copies_and_commits_the_manifest() {
    let sandbox = Sandbox::new();
    let root = init_repo(&sandbox);
    let root_arg = path_arg(&root);
    let source = sandbox.root.join("tool.json");
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&app_manifest(
            None,
            "https://example.invalid/t-{{ version }}.zip",
            None
        ))
        .unwrap()
    );
    write(&source, &text);

    let before = sandbox.snapshot();
    maintain(
        &sandbox,
        &[
            "repo",
            "add",
            &path_arg(&source),
            "--root",
            &root_arg,
            "--dry-run",
        ],
    )
    .success()
    .stdout_has("DRY-RUN: would commit 'chore: added tool'");
    assert_eq!(sandbox.snapshot(), before);

    maintain(
        &sandbox,
        &["repo", "add", &path_arg(&source), "--root", &root_arg],
    )
    .success()
    .stdout_has("Added 'tool'");
    assert_eq!(
        fs::read_to_string(root.join("manifests/tool.json")).unwrap(),
        text
    );
    assert_eq!(
        commit_messages(&root),
        ["chore: added tool", "chore: initialize repository"]
    );
    maintain(
        &sandbox,
        &["repo", "add", &path_arg(&source), "--root", &root_arg],
    )
    .code(1)
    .stderr_has("already in the repository");

    let invalid = sandbox.root.join("broken.json");
    write(&invalid, r#"{ "description": "no updates" }"#);
    let hidden = sandbox.root.join(".hidden.json");
    write(&hidden, &text);
    for file in [&invalid, &hidden] {
        maintain(
            &sandbox,
            &["repo", "add", &path_arg(file), "--root", &root_arg],
        )
        .code(1)
        .stderr_has("was not added");
    }
    assert_eq!(commit_messages(&root).len(), 2);
    assert_eq!(
        file_names(&root.join("manifests")),
        [".gitkeep", "tool.json"]
    );

    sandbox
        .run(&[
            "repo",
            "add",
            &path_arg(&source),
            "--root",
            &path_arg(&sandbox.root),
        ])
        .code(1)
        .stderr_has("is not a repository");
}

fn tracked(server: &HttpServer, version: Option<&str>, document: &str, path: &str) -> String {
    let mut manifest = app_manifest(version, "https://example.invalid/a-{{ version }}.zip", None);
    manifest["updates"] = json!({
        "type": "xml",
        "url": server.url(document),
        "path": path,
        "match": "^v(\\d+\\.){2}(\\d)$"
    });
    format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap())
}

#[test]
fn update_changes_only_the_version_with_one_commit_per_app() {
    let server = HttpServer::start(vec![(
        "/versions.xml",
        b"<Latest><Name>x</Name><Version>v1.2.3</Version></Latest>".to_vec(),
    )]);
    let sandbox = Sandbox::new();
    let root = init_repo(&sandbox);
    let root_arg = path_arg(&root);
    let fresh = tracked(&server, None, "/versions.xml", "Latest\\Version");
    let old = tracked(&server, Some("1.0.0"), "/versions.xml", "Latest/Version");
    let current = tracked(&server, Some("1.2.3"), "/versions.xml", "Latest\\Version");
    let broken = tracked(&server, Some("1.0.0"), "/missing.xml", "Latest\\Version");
    for (app, text) in [
        ("fresh", &fresh),
        ("old", &old),
        ("current", &current),
        ("broken", &broken),
    ] {
        write(&root.join(format!("manifests/{app}.json")), text);
    }

    let before = sandbox.snapshot();
    maintain(
        &sandbox,
        &["repo", "update", "--root", &root_arg, "--dry-run"],
    )
    .code(1)
    .stdout_has("DRY-RUN: would update old from 1.0.0 to 1.2.3")
    .stdout_has("DRY-RUN: would update fresh from none to 1.2.3")
    .stdout_has("current is up to date")
    .stderr_has("broken: could not fetch");
    assert_eq!(sandbox.snapshot(), before);

    maintain(&sandbox, &["repo", "update", "--root", &root_arg])
        .code(1)
        .stdout_has("Updated old from 1.0.0 to 1.2.3");
    assert_eq!(
        fs::read_to_string(root.join("manifests/old.json")).unwrap(),
        old.replace("\"1.0.0\"", "\"1.2.3\""),
        "only the version may change"
    );
    let fresh_now: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("manifests/fresh.json")).unwrap())
            .unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(&fresh).unwrap();
    expected["version"] = json!("1.2.3");
    assert_eq!(fresh_now, expected);
    assert_eq!(
        fs::read_to_string(root.join("manifests/current.json")).unwrap(),
        current
    );
    assert_eq!(
        fs::read_to_string(root.join("manifests/broken.json")).unwrap(),
        broken
    );
    assert_eq!(
        commit_messages(&root),
        [
            "update: old to 1.2.3",
            "update: fresh to 1.2.3",
            "chore: initialize repository"
        ]
    );

    // Nothing new upstream: no changes, no commits.
    maintain(
        &sandbox,
        &["repo", "update", "old", "fresh", "--root", &root_arg],
    )
    .success()
    .stdout_has("Every manifest is up to date.");
    assert_eq!(commit_messages(&root).len(), 3);

    for name in HOSTILE_NAMES
        .iter()
        .filter(|name| !name.is_empty() && !name.starts_with('-'))
    {
        let run = maintain(&sandbox, &["repo", "update", name, "--root", &root_arg]);
        assert_ne!(run.code, 0, "repo update {name:?} succeeded\n{run}");
    }
}

#[test]
fn update_refuses_unusable_versions() {
    let server = HttpServer::start(vec![(
        "/latest.json",
        br#"{ "version": "../../escape" }"#.to_vec(),
    )]);
    let sandbox = Sandbox::new();
    let root = init_repo(&sandbox);
    let mut manifest = app_manifest(Some("1.0"), "https://example.invalid/a.zip", None);
    manifest["updates"] =
        json!({ "type": "json", "url": server.url("/latest.json"), "path": "version" });
    let text = manifest.to_string();
    write(&root.join("manifests/tool.json"), &text);
    maintain(&sandbox, &["repo", "update", "--root", &path_arg(&root)])
        .code(1)
        .stderr_has("not a usable version");
    assert_eq!(
        fs::read_to_string(root.join("manifests/tool.json")).unwrap(),
        text
    );
}

#[test]
fn update_push_sends_commits_to_the_upstream_with_git2() {
    let server = HttpServer::start(vec![(
        "/versions.xml",
        b"<Latest><Version>v2.0.1</Version></Latest>".to_vec(),
    )]);
    let sandbox = Sandbox::new();
    let root = init_repo(&sandbox);
    let bare_path = sandbox.root.join("remote/published.git");
    let bare = git2::Repository::init_bare(&bare_path).unwrap();
    let local = git2::Repository::open(&root).unwrap();
    local.remote("origin", &path_arg(&bare_path)).unwrap();
    write(
        &root.join("manifests/tool.json"),
        &tracked(&server, Some("1.0.0"), "/versions.xml", "Latest\\Version"),
    );

    maintain(
        &sandbox,
        &["repo", "update", "--push", "--root", &path_arg(&root)],
    )
    .success()
    .stdout_has("Pushed 1 commit(s) to origin/");
    let branch = local.head().unwrap().shorthand().unwrap().to_string();
    let published = bare
        .find_reference(&format!("refs/heads/{branch}"))
        .unwrap()
        .peel_to_commit()
        .unwrap();
    assert_eq!(published.summary().unwrap(), Some("update: tool to 2.0.1"));
    assert_eq!(
        published.id(),
        local.head().unwrap().peel_to_commit().unwrap().id()
    );
}

#[test]
fn check_reports_issues_in_every_format() {
    let sandbox = Sandbox::new();
    let root = init_repo(&sandbox);
    let root_arg = path_arg(&root);
    write(
        &root.join("manifests/good.json"),
        &app_manifest(
            Some("1.0"),
            "https://example.invalid/a.zip",
            Some("{{ url }}.sha256"),
        )
        .to_string(),
    );
    sandbox
        .run(&["repo", "check", "--root", &root_arg])
        .success()
        .stdout_has("Repository 'my-repo': 1 manifest(s), 0 error(s), 0 warning(s).");

    write(&root.join("manifests/broken.json"), "{ nope");
    write(
        &root.join("manifests/risky.json"),
        &app_manifest(None, "https://example.invalid/{{ token }}.zip", None).to_string(),
    );
    let text = sandbox.run(&["repo", "check", "--root", &root_arg]);
    text.code(1)
        .stdout_has("error    broken: invalid JSON")
        .stdout_has("error    risky: download: unknown variable 'token'")
        .stdout_has("warning  risky: no checksum")
        .stdout_has("warning  risky: no version yet")
        .stdout_has("3 manifest(s), 2 error(s), 2 warning(s)");

    let json_run = sandbox.run(&["repo", "check", "-f", "json", "--root", &root_arg]);
    json_run.code(1);
    let report: serde_json::Value = serde_json::from_str(&json_run.stdout).unwrap();
    assert_eq!(report["repository"], json!("my-repo"));
    assert_eq!(report["errors"], json!(2));
    assert_eq!(report["issues"].as_array().unwrap().len(), 4);

    sandbox
        .run(&["repo", "check", "-f", "xml", "--root", &root_arg])
        .code(1)
        .stdout_has("<?xml version=\"1.0\"")
        .stdout_has("<issue app=\"risky\" severity=\"error\">");

    let html = sandbox.root.join("report.html");
    sandbox
        .run(&[
            "repo",
            "check",
            "-f",
            "html",
            "-o",
            &path_arg(&html),
            "--root",
            &root_arg,
        ])
        .code(1)
        .stdout_has("Wrote the report");
    let html = fs::read_to_string(html).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>") && html.contains("unknown variable"));

    sandbox
        .run(&["repo", "check", "-f", "pdf", "--root", &root_arg])
        .code(2)
        .stderr_has("needs --output");
    let pdf = sandbox.root.join("report.pdf");
    sandbox
        .run(&[
            "repo",
            "check",
            "-f",
            "pdf",
            "-o",
            &path_arg(&pdf),
            "--root",
            &root_arg,
        ])
        .code(1);
    assert!(fs::read(pdf).unwrap().starts_with(b"%PDF-"));
}

/// A maintainer clone of an upstream repository that already has `other`.
fn cloned_repo(sandbox: &Sandbox) -> (GitRemote, PathBuf) {
    let upstream = GitRemote::new(sandbox.root.join("remote/upstream"));
    upstream.commit_file("repo.json", DETAILS, "details");
    upstream.commit_file("manifests/other.json", &hello(), "chore: added other");
    let root = sandbox.root.join("clone");
    git2::Repository::clone(&upstream.url(), &root).unwrap();
    (upstream, root)
}

fn tool_manifest(sandbox: &Sandbox) -> PathBuf {
    let source = sandbox.root.join("tool.json");
    write(
        &source,
        &app_manifest(None, "https://example.invalid/t-{{ version }}.zip", None).to_string(),
    );
    source
}

#[test]
fn add_pulls_the_default_branch_before_adding() {
    let sandbox = Sandbox::new();
    let (upstream, root) = cloned_repo(&sandbox);
    upstream.commit_file("manifests/newer.json", &hello(), "chore: added newer");
    let source = tool_manifest(&sandbox);
    let root_arg = path_arg(&root);

    let before = sandbox.snapshot();
    maintain(
        &sandbox,
        &[
            "repo",
            "add",
            &path_arg(&source),
            "--root",
            &root_arg,
            "--dry-run",
        ],
    )
    .success()
    .stdout_has("DRY-RUN: would pull the default branch");
    assert_eq!(sandbox.snapshot(), before, "a dry run must not pull");

    let run = maintain(
        &sandbox,
        &["repo", "add", &path_arg(&source), "--root", &root_arg],
    );
    run.success()
        .stdout_has("Pulled '")
        .stdout_has("Added 'tool'");
    assert!(
        !run.stderr.contains("no version"),
        "a new manifest needs no version\n{run}"
    );
    assert!(
        root.join("manifests/newer.json").is_file(),
        "upstream work was not pulled"
    );
    assert_eq!(
        commit_messages(&root)[..3],
        [
            "chore: added tool",
            "chore: added newer",
            "chore: added other"
        ]
    );
}

#[test]
fn add_refuses_apps_that_upstream_already_added() {
    let sandbox = Sandbox::new();
    let (upstream, root) = cloned_repo(&sandbox);
    upstream.commit_file("manifests/tool.json", &hello(), "chore: added tool");
    let source = tool_manifest(&sandbox);
    maintain(
        &sandbox,
        &[
            "repo",
            "add",
            &path_arg(&source),
            "--root",
            &path_arg(&root),
        ],
    )
    .code(1)
    .stdout_has("Pulled '")
    .stderr_has("already in the repository");
    assert_eq!(
        fs::read_to_string(root.join("manifests/tool.json")).unwrap(),
        hello(),
        "upstream's manifest must be kept"
    );
}

#[test]
fn add_refuses_to_pull_over_local_commits_or_another_branch() {
    let sandbox = Sandbox::new();
    let (upstream, root) = cloned_repo(&sandbox);
    let source = tool_manifest(&sandbox);
    let root_arg = path_arg(&root);

    // Local work the remote does not have, and different work upstream.
    let local = GitRemote::new(root.clone());
    local.commit_file("manifests/local.json", &hello(), "local change");
    upstream.commit_file("manifests/remote.json", &hello(), "remote change");
    maintain(
        &sandbox,
        &["repo", "add", &path_arg(&source), "--root", &root_arg],
    )
    .code(1)
    .stderr_has("has commits that 'origin' does not");
    assert!(!root.join("manifests/tool.json").exists());
    assert!(
        root.join("manifests/local.json").is_file(),
        "local work must be kept"
    );

    // Not on the default branch.
    let repo = git2::Repository::open(&root).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("feature", &head, false).unwrap();
    repo.set_head("refs/heads/feature").unwrap();
    maintain(
        &sandbox,
        &["repo", "add", &path_arg(&source), "--root", &root_arg],
    )
    .code(1)
    .stderr_has("before adding apps");
    assert!(!root.join("manifests/tool.json").exists());
}
