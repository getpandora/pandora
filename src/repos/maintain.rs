//! Maintaining a repository: `pandora repo init|add|update|check`.
//!
//! `repo update` is meant for CI (the workflow `repo init` writes runs it every 30
//! minutes): it looks up each app's latest release through its `updates` section and only
//! rewrites the manifest's `version`, one commit per app.

use super::check::{self, Format, Issue, Report, Severity};
use super::manifest::{self, Manifest};
use super::{read_details, valid_name, RepoDetails, DETAILS_FILE, MANIFESTS_DIR};
use git2::Repository;
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::fs;

const WORKFLOW: &str = r#"# Written by 'pandora repo init'. Every 30 minutes, set each manifest's version to the
# latest release (one commit per app) and publish a report of manifest issues.
# Set the repository variable PANDORA_GIT_URL to the git URL Pandora is installed from.
name: Update manifests

on:
  schedule:
    - cron: "*/30 * * * *"
  workflow_dispatch:

permissions:
  contents: write

concurrency:
  group: update-manifests
  cancel-in-progress: false

jobs:
  update:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Cache Pandora
        id: cache
        uses: actions/cache@v4
        with:
          path: ~/.cargo/bin/pandora
          key: pandora-${{ vars.PANDORA_GIT_URL }}
      - name: Install Pandora
        if: steps.cache.outputs.cache-hit != 'true'
        run: cargo install --locked --git "${{ vars.PANDORA_GIT_URL }}" pandora
      - name: Update versions
        run: pandora repo update --push
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          PANDORA_GIT_NAME: github-actions[bot]
          PANDORA_GIT_EMAIL: 41898282+github-actions[bot]@users.noreply.github.com
      - name: Check manifests
        if: always()
        continue-on-error: true
        run: pandora repo check --format html --output report.html
      - uses: actions/upload-artifact@v4
        if: always()
        with:
          name: manifest-report
          path: report.html
          if-no-files-found: ignore
"#;

// ---------------------------------------------------------------------------------------
// init

pub async fn init(dir: &Path, name: Option<&str>, no_git: bool, dry_run: bool) -> i32 {
    let name = match name {
        Some(name) => name.to_string(),
        None => std::fs::canonicalize(dir)
            .unwrap_or_else(|_| dir.to_path_buf())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    if !valid_name(&name) {
        eprintln!("pandora repo init: '{name}' is not a valid repository name; pass --name.");
        return 2;
    }
    if fs::try_exists(dir.join(DETAILS_FILE))
        .await
        .unwrap_or(false)
    {
        eprintln!(
            "pandora repo init: {} already has {DETAILS_FILE}.",
            dir.display()
        );
        return 1;
    }
    if !no_git {
        if let Err(error) = git_identity(dir) {
            eprintln!("pandora repo init: {error}");
            return 1;
        }
    }

    let details = RepoDetails {
        name: name.clone(),
        description: None,
    };
    let files: Vec<(PathBuf, String)> = vec![
        (
            PathBuf::from(DETAILS_FILE),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&details).expect("details serialize")
            ),
        ),
        (PathBuf::from(MANIFESTS_DIR).join(".gitkeep"), String::new()),
        (
            PathBuf::from(".github/workflows/update.yml"),
            WORKFLOW.to_string(),
        ),
        (
            PathBuf::from("README.md"),
            format!(
                "# {name}\n\nA Pandora repository. Register it with `pandora repo register <url>`.\n\n\
                 Add an app with `pandora repo add <manifest.json>`; CI keeps every `version` current.\n"
            ),
        ),
    ];
    if dry_run {
        for (path, _) in &files {
            println!("DRY-RUN: would create {}.", dir.join(path).display());
        }
        if !no_git {
            println!(
                "DRY-RUN: would create a git repository and commit 'chore: initialize repository'."
            );
        }
        return 0;
    }
    for (path, contents) in &files {
        let target = dir.join(path);
        if fs::try_exists(&target).await.unwrap_or(false) {
            continue;
        }
        if let Some(parent) = target.parent() {
            if let Err(error) = fs::create_dir_all(parent).await {
                eprintln!(
                    "pandora repo init: could not create {}: {error}",
                    parent.display()
                );
                return 1;
            }
        }
        if let Err(error) = fs::write(&target, contents).await {
            eprintln!(
                "pandora repo init: could not write {}: {error}",
                target.display()
            );
            return 1;
        }
    }
    if !no_git {
        let paths = files
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        let root = dir.to_path_buf();
        let result = tokio::task::spawn_blocking(move || {
            Repository::open(&root)
                .or_else(|_| Repository::init(&root))
                .map_err(|error| format!("could not create a git repository: {error}"))?;
            commit(&root, &paths, "chore: initialize repository")
        })
        .await
        .unwrap_or_else(|error| Err(format!("git worker failed: {error}")));
        if let Err(error) = result {
            eprintln!("pandora repo init: {error}");
            return 1;
        }
    }
    println!("Initialized repository '{name}' in {}.", dir.display());
    0
}

// ---------------------------------------------------------------------------------------
// add

pub async fn add(root: &Path, manifest_path: &Path, dry_run: bool) -> i32 {
    if let Err(error) = read_details(root).await {
        eprintln!(
            "pandora repo add: {} is not a repository: {error}",
            root.display()
        );
        return 1;
    }
    let app = manifest_path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let contents = match fs::read_to_string(manifest_path).await {
        Ok(contents) => contents,
        Err(error) => {
            eprintln!(
                "pandora repo add: could not read {}: {error}",
                manifest_path.display()
            );
            return 1;
        }
    };
    let value: Value = match serde_json::from_str(contents.trim_start_matches('\u{feff}')) {
        Ok(value) => value,
        Err(error) => {
            eprintln!(
                "pandora repo add: invalid JSON in {}: {error}",
                manifest_path.display()
            );
            return 1;
        }
    };
    let issues = check::analyze(&app, &value);
    if issues.iter().any(|issue| issue.severity == Severity::Error) {
        eprintln!("pandora repo add: '{app}' was not added:");
        for issue in issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
        {
            eprintln!("- {}", issue.message);
        }
        return 1;
    }
    let git = Repository::open(root).is_ok();
    if git {
        if dry_run {
            println!("DRY-RUN: would pull the default branch from the remote first.");
        } else {
            let pull_root = root.to_path_buf();
            match tokio::task::spawn_blocking(move || pull_default_branch(&pull_root))
                .await
                .unwrap_or_else(|error| Err(format!("git worker failed: {error}")))
            {
                Ok(Some(message)) => println!("{message}"),
                Ok(None) => {}
                Err(error) => {
                    eprintln!("pandora repo add: {error}");
                    return 1;
                }
            }
        }
    }
    let relative = PathBuf::from(MANIFESTS_DIR).join(format!("{app}.json"));
    let target = root.join(&relative);
    if fs::try_exists(&target).await.unwrap_or(false) {
        eprintln!("pandora repo add: '{app}' is already in the repository.");
        return 1;
    }
    if dry_run {
        println!("DRY-RUN: would add {}.", target.display());
        if git {
            println!("DRY-RUN: would commit 'chore: added {app}'.");
        }
        return 0;
    }
    if let Err(error) = fs::create_dir_all(root.join(MANIFESTS_DIR)).await {
        eprintln!("pandora repo add: could not create {MANIFESTS_DIR}: {error}");
        return 1;
    }
    if let Err(error) = fs::write(&target, &contents).await {
        eprintln!(
            "pandora repo add: could not write {}: {error}",
            target.display()
        );
        return 1;
    }
    if git {
        let message = format!("chore: added {app}");
        if let Err(error) = commit_blocking(root, vec![relative], message).await {
            let _ = fs::remove_file(&target).await;
            eprintln!("pandora repo add: {error}");
            return 1;
        }
    }
    // A new manifest has no version yet: CI sets it with `pandora repo update`.
    for issue in issues
        .iter()
        .filter(|issue| !issue.message.starts_with("no version yet"))
    {
        eprintln!("warning: {app}: {}", issue.message);
    }
    println!("Added '{app}'.");
    0
}

// ---------------------------------------------------------------------------------------
// update

pub async fn update(root: &Path, apps: &[String], push: bool, dry_run: bool) -> i32 {
    if let Err(error) = read_details(root).await {
        eprintln!(
            "pandora repo update: {} is not a repository: {error}",
            root.display()
        );
        return 1;
    }
    let apps = if apps.is_empty() {
        match manifest_names(root).await {
            Ok(apps) => apps,
            Err(error) => {
                eprintln!("pandora repo update: {error}");
                return 1;
            }
        }
    } else if let Some(app) = apps.iter().find(|app| !valid_name(app)) {
        eprintln!("pandora repo update: invalid app name '{app}'.");
        return 2;
    } else {
        apps.to_vec()
    };
    let git = Repository::open(root).is_ok();
    let client = match http_client() {
        Ok(client) => client,
        Err(error) => {
            eprintln!("pandora repo update: {error}");
            return 1;
        }
    };

    let mut failed = false;
    let mut updated = 0usize;
    for app in apps {
        match update_app(root, &app, &client, git, dry_run).await {
            Ok(Some((old, new))) => {
                updated += 1;
                let old = old.as_deref().unwrap_or("none");
                if dry_run {
                    println!("DRY-RUN: would update {app} from {old} to {new}.");
                } else {
                    println!("Updated {app} from {old} to {new}.");
                }
            }
            Ok(None) => println!("{app} is up to date."),
            Err(error) => {
                eprintln!("pandora repo update: {app}: {error}");
                failed = true;
            }
        }
    }
    if updated == 0 && !failed {
        println!("Every manifest is up to date.");
    }
    if push && updated > 0 {
        if dry_run {
            println!("DRY-RUN: would push {updated} commit(s).");
        } else if !git {
            eprintln!("pandora repo update: --push needs a git repository.");
            failed = true;
        } else {
            let root = root.to_path_buf();
            match tokio::task::spawn_blocking(move || push_head(&root))
                .await
                .unwrap_or_else(|error| Err(format!("git worker failed: {error}")))
            {
                Ok(target) => println!("Pushed {updated} commit(s) to {target}."),
                Err(error) => {
                    eprintln!("pandora repo update: {error}");
                    failed = true;
                }
            }
        }
    }
    i32::from(failed)
}

async fn update_app(
    root: &Path,
    app: &str,
    client: &reqwest::Client,
    git: bool,
    dry_run: bool,
) -> Result<Option<(Option<String>, String)>, String> {
    let relative = PathBuf::from(MANIFESTS_DIR).join(format!("{app}.json"));
    let path = root.join(&relative);
    let text = fs::read_to_string(&path)
        .await
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("invalid JSON: {error}"))?;
    let manifest = Manifest::parse(&value)?;
    let body = fetch(client, &manifest.updates.url).await?;
    let latest = manifest::extract_version(&manifest.updates, &body)?;
    if manifest.version.as_deref() == Some(latest.as_str()) {
        return Ok(None);
    }
    if dry_run {
        return Ok(Some((manifest.version, latest)));
    }
    let new_text = set_version(&text, &value, &latest)?;
    fs::write(&path, new_text)
        .await
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    if git {
        let message = format!("update: {app} to {latest}");
        if let Err(error) = commit_blocking(root, vec![relative], message).await {
            let _ = fs::write(&path, &text).await;
            return Err(error);
        }
    }
    Ok(Some((manifest.version, latest)))
}

/// Replaces (or inserts) only the top-level `version`, keeping the rest of the file as it
/// was written; the result is checked to differ from the original in `version` alone.
fn set_version(text: &str, original: &Value, version: &str) -> Result<String, String> {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    let pattern = VERSION.get_or_init(|| {
        Regex::new(r#"("version"\s*:\s*)"(?:[^"\\]|\\.)*""#).expect("valid version regex")
    });
    let quoted = serde_json::to_string(version).expect("string serializes");
    let updated = if original.get("version").is_some() {
        pattern
            .replacen(text, 1, |captures: &regex::Captures| {
                format!("{}{quoted}", &captures[1])
            })
            .into_owned()
    } else {
        let open = text.find('{').ok_or("manifest is not an object")?;
        let after = &text[open + 1..];
        let indent: String = after
            .trim_start_matches(['\r', '\n'])
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        format!(
            "{}{newline}{indent}\"version\": {quoted},{}",
            &text[..=open],
            after
        )
    };

    let mut expected = original.clone();
    expected["version"] = Value::String(version.to_string());
    let actual: Value = serde_json::from_str(updated.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("could not rewrite the version: {error}"))?;
    if actual != expected {
        return Err("could not rewrite the version without changing other fields".to_string());
    }
    Ok(updated)
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("pandora/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("could not create an HTTP client: {error}"))
}

pub(crate) async fn fetch(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("invalid URL '{url}': {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("unsupported URL scheme in '{url}'"));
    }
    client
        .get(parsed)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("could not fetch '{url}': {error}"))?
        .text()
        .await
        .map_err(|error| format!("could not read '{url}': {error}"))
}

// ---------------------------------------------------------------------------------------
// check

pub async fn check(root: &Path, format: Format, output: Option<&Path>) -> i32 {
    let details = match read_details(root).await {
        Ok(details) => details,
        Err(error) => {
            eprintln!(
                "pandora repo check: {} is not a repository: {error}",
                root.display()
            );
            return 1;
        }
    };
    if format == Format::Pdf && output.is_none() {
        eprintln!("pandora repo check: a PDF report needs --output <file>.");
        return 2;
    }
    let apps = match manifest_names(root).await {
        Ok(apps) => apps,
        Err(error) => {
            eprintln!("pandora repo check: {error}");
            return 1;
        }
    };
    let mut issues = Vec::new();
    for app in &apps {
        let path = root.join(MANIFESTS_DIR).join(format!("{app}.json"));
        let parsed = fs::read_to_string(&path)
            .await
            .map_err(|error| format!("could not read the manifest: {error}"))
            .and_then(|text| {
                serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
                    .map_err(|error| format!("invalid JSON: {error}"))
            });
        match parsed {
            Ok(value) => issues.extend(check::analyze(app, &value)),
            Err(message) => issues.push(Issue {
                app: app.clone(),
                severity: Severity::Error,
                message,
            }),
        }
    }
    let report = Report::new(&details.name, apps.len(), issues);
    let bytes = check::render(&report, format);
    match output {
        Some(path) => {
            if let Err(error) = fs::write(path, bytes).await {
                eprintln!(
                    "pandora repo check: could not write {}: {error}",
                    path.display()
                );
                return 1;
            }
            println!(
                "Wrote the report to {} ({} error(s), {} warning(s)).",
                path.display(),
                report.errors,
                report.warnings
            );
        }
        None => {
            use std::io::Write;
            let _ = std::io::stdout().write_all(&bytes);
        }
    }
    i32::from(report.errors > 0)
}

// ---------------------------------------------------------------------------------------
// helpers

async fn manifest_names(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(MANIFESTS_DIR);
    let mut entries = fs::read_dir(&dir)
        .await
        .map_err(|error| format!("could not read {}: {error}", dir.display()))?;
    let mut names = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("could not read {}: {error}", dir.display()))?
    {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            if let Some(stem) = path.file_stem() {
                names.push(stem.to_string_lossy().into_owned());
            }
        }
    }
    names.sort_unstable();
    Ok(names)
}

/// The commit identity: `PANDORA_GIT_NAME`/`PANDORA_GIT_EMAIL`, else git's `user.name`
/// and `user.email`. Commits are never made under an invented identity.
fn signature(repo: Option<&Repository>) -> Result<git2::Signature<'static>, String> {
    if let (Ok(name), Ok(email)) = (
        std::env::var("PANDORA_GIT_NAME"),
        std::env::var("PANDORA_GIT_EMAIL"),
    ) {
        return git2::Signature::now(&name, &email)
            .map_err(|error| format!("invalid PANDORA_GIT_NAME/PANDORA_GIT_EMAIL: {error}"));
    }
    let config = match repo {
        Some(repo) => repo.config(),
        None => git2::Config::open_default(),
    }
    .map_err(|error| format!("could not read the git configuration: {error}"))?;
    match (config.get_string("user.name"), config.get_string("user.email")) {
        (Ok(name), Ok(email)) => git2::Signature::now(&name, &email)
            .map_err(|error| format!("invalid git identity: {error}")),
        _ => Err(
            "no git identity: set git 'user.name' and 'user.email' (or PANDORA_GIT_NAME and PANDORA_GIT_EMAIL)"
                .to_string(),
        ),
    }
}

fn git_identity(dir: &Path) -> Result<(), String> {
    let repo = Repository::open(dir).ok();
    signature(repo.as_ref())
        .map(|_| ())
        .map_err(|error| format!("{error}, or pass --no-git"))
}

/// Credentials for remotes: `GITHUB_TOKEN`/`GIT_TOKEN` over HTTPS, the SSH agent over SSH.
fn remote_callbacks() -> git2::RemoteCallbacks<'static> {
    let token = std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GIT_TOKEN"))
        .ok();
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.credentials(move |_url, username, allowed| {
        if allowed.contains(git2::CredentialType::USER_PASS_PLAINTEXT) {
            if let Some(token) = &token {
                return git2::Cred::userpass_plaintext("x-access-token", token);
            }
        }
        if allowed.contains(git2::CredentialType::SSH_KEY) {
            return git2::Cred::ssh_key_from_agent(username.unwrap_or("git"));
        }
        git2::Cred::default()
    });
    callbacks
}

/// Fast-forwards the checked-out default branch from `origin` (or the only remote).
/// Returns what happened, or `None` when the repository has no remote. Never merges:
/// local commits the remote does not have stop the pull.
fn pull_default_branch(root: &Path) -> Result<Option<String>, String> {
    let repo = Repository::open(root).map_err(|error| format!("could not open git: {error}"))?;
    let remotes = repo
        .remotes()
        .map_err(|error| format!("could not list git remotes: {error}"))?;
    let names: Vec<&str> = remotes.iter().flatten().flatten().collect();
    let remote_name = match names.as_slice() {
        [] => return Ok(None),
        names if names.contains(&"origin") => "origin",
        [only] => only,
        _ => {
            return Err(
                "several git remotes and none is 'origin'; cannot choose one to pull".to_string(),
            )
        }
    }
    .to_string();
    let mut remote = repo
        .find_remote(&remote_name)
        .map_err(|error| format!("no remote '{remote_name}': {error}"))?;
    remote
        .connect_auth(git2::Direction::Fetch, Some(remote_callbacks()), None)
        .map_err(|error| format!("could not connect to '{remote_name}': {error}"))?;
    let default = match remote.default_branch() {
        Ok(name) => name.as_str().unwrap_or_default().to_string(),
        // An empty remote has no default branch yet: nothing to pull.
        Err(_) => return Ok(None),
    };
    remote
        .disconnect()
        .map_err(|error| format!("could not disconnect from '{remote_name}': {error}"))?;
    let branch = default
        .strip_prefix("refs/heads/")
        .ok_or_else(|| format!("'{remote_name}' has an unusual default branch '{default}'"))?
        .to_string();

    let head = repo
        .head()
        .map_err(|error| format!("could not read HEAD: {error}"))?;
    if head.name().ok() != Some(default.as_str()) {
        return Err(format!(
            "check out '{branch}', the default branch of '{remote_name}', before adding apps"
        ));
    }
    let tracking = format!("refs/remotes/{remote_name}/{branch}");
    let mut options = git2::FetchOptions::new();
    options.remote_callbacks(remote_callbacks());
    remote
        .fetch(
            &[format!("+{default}:{tracking}").as_str()],
            Some(&mut options),
            None,
        )
        .map_err(|error| format!("could not fetch '{branch}' from '{remote_name}': {error}"))?;

    let fetched = repo
        .find_reference(&tracking)
        .and_then(|reference| repo.reference_to_annotated_commit(&reference))
        .map_err(|error| format!("could not read the fetched '{branch}': {error}"))?;
    let (analysis, _) = repo
        .merge_analysis(&[&fetched])
        .map_err(|error| format!("could not compare with '{remote_name}/{branch}': {error}"))?;
    if analysis.is_up_to_date() {
        return Ok(Some(format!(
            "'{branch}' is up to date with '{remote_name}'."
        )));
    }
    if !analysis.is_fast_forward() {
        return Err(format!(
            "'{branch}' has commits that '{remote_name}' does not; push or reset them before adding apps"
        ));
    }
    let target = repo
        .find_object(fetched.id(), None)
        .map_err(|error| format!("could not load '{remote_name}/{branch}': {error}"))?;
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_tree(&target, Some(&mut checkout))
        .map_err(|error| format!("could not check out '{remote_name}/{branch}': {error}"))?;
    repo.find_reference(&default)
        .and_then(|mut reference| {
            reference.set_target(fetched.id(), "pandora repo add: fast-forward")
        })
        .map_err(|error| format!("could not advance '{branch}': {error}"))?;
    Ok(Some(format!("Pulled '{branch}' from '{remote_name}'.")))
}

/// Pushes the current branch to its upstream (or `origin`). HTTPS remotes use
/// `GITHUB_TOKEN`/`GIT_TOKEN` when set; SSH remotes use the SSH agent.
fn push_head(root: &Path) -> Result<String, String> {
    let repo = Repository::open(root).map_err(|error| format!("could not open git: {error}"))?;
    let head = repo
        .head()
        .map_err(|error| format!("could not read HEAD: {error}"))?;
    let branch = head
        .shorthand()
        .ok()
        .filter(|_| head.is_branch())
        .ok_or("HEAD is detached; check out a branch to push")?
        .to_string();
    let remote_name = repo
        .branch_upstream_remote(&format!("refs/heads/{branch}"))
        .ok()
        .and_then(|name| name.as_str().ok().map(str::to_string))
        .unwrap_or_else(|| "origin".to_string());
    let mut remote = repo
        .find_remote(&remote_name)
        .map_err(|error| format!("no remote '{remote_name}': {error}"))?;

    let mut callbacks = remote_callbacks();
    let rejected = std::rc::Rc::new(std::cell::RefCell::new(None));
    let rejected_in_callback = rejected.clone();
    callbacks.push_update_reference(move |reference, status| {
        if let Some(status) = status {
            *rejected_in_callback.borrow_mut() = Some(format!("{reference}: {status}"));
        }
        Ok(())
    });
    let mut options = git2::PushOptions::new();
    options.remote_callbacks(callbacks);
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    remote
        .push(&[refspec.as_str()], Some(&mut options))
        .map_err(|error| format!("could not push to '{remote_name}': {error}"))?;
    if let Some(reason) = rejected.borrow_mut().take() {
        return Err(format!("'{remote_name}' rejected the push: {reason}"));
    }
    Ok(format!("{remote_name}/{branch}"))
}

async fn commit_blocking(root: &Path, paths: Vec<PathBuf>, message: String) -> Result<(), String> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || commit(&root, &paths, &message))
        .await
        .unwrap_or_else(|error| Err(format!("git worker failed: {error}")))
}

/// Stages exactly `paths` (relative to `root`) and commits them on the current branch.
fn commit(root: &Path, paths: &[PathBuf], message: &str) -> Result<(), String> {
    let repo = Repository::open(root).map_err(|error| format!("could not open git: {error}"))?;
    let signature = signature(Some(&repo))?;
    let mut index = repo
        .index()
        .map_err(|error| format!("could not open the git index: {error}"))?;
    for path in paths {
        let unix_path = PathBuf::from(path.to_string_lossy().replace('\\', "/"));
        index
            .add_path(&unix_path)
            .map_err(|error| format!("could not stage {}: {error}", path.display()))?;
    }
    index
        .write()
        .map_err(|error| format!("could not write the git index: {error}"))?;
    let tree_id = index
        .write_tree()
        .map_err(|error| format!("could not write the git tree: {error}"))?;
    let tree = repo
        .find_tree(tree_id)
        .map_err(|error| format!("could not read the git tree: {error}"))?;
    let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
    let parents = parent.iter().collect::<Vec<_>>();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        message,
        &tree,
        &parents,
    )
    .map_err(|error| format!("could not commit: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::set_version;
    use serde_json::Value;

    #[test]
    fn set_version_changes_only_the_version() {
        let text =
            "{\n    \"description\": \"x\",\n    \"version\": \"1.0\",\n    \"url\": \"u\"\n}\n";
        let value: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            set_version(text, &value, "2.0").unwrap(),
            text.replace("1.0", "2.0")
        );

        let text = "{\r\n  \"description\": \"x\"\r\n}";
        let value: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            set_version(text, &value, "1.1").unwrap(),
            "{\r\n  \"version\": \"1.1\",\r\n  \"description\": \"x\"\r\n}"
        );
    }
}
