//! App repositories: using them (`list`, `known`, `register`, `sync`, `remove`) and
//! maintaining them (`init`, `add`, `update`, `check` in [`maintain`]).
//!
//! A repository is a directory (normally a git repository) with `repo.json` describing it
//! and one manifest per app in `manifests/<app>.json`.

pub mod check;
pub mod maintain;
pub mod manifest;
pub mod manifests;

use crate::cli::commands::{RepoArgs, RepoOperation};
use crate::system::runtime::RuntimeLayout;
use git2::build::{CheckoutBuilder, RepoBuilder};
use git2::{FetchOptions, RemoteCallbacks, Repository};
use indicatif::{ProgressBar, ProgressStyle};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::fs;

/// `repo.json` at a repository's root.
#[derive(Debug, Serialize, Deserialize)]
pub struct RepoDetails {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub const DETAILS_FILE: &str = "repo.json";
pub const MANIFESTS_DIR: &str = "manifests";

/// Repository names and URLs from `repos.json`, embedded at build time.
fn known_repos() -> &'static BTreeMap<String, String> {
    static KNOWN: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        serde_json::from_str(include_str!("../../repos.json"))
            .expect("repos.json must map repository names to URLs")
    })
}

pub async fn run(layout: &RuntimeLayout, args: &RepoArgs, dry_run: bool) -> i32 {
    match args.operation.as_ref() {
        Some(RepoOperation::List) => list(layout).await,
        Some(RepoOperation::Known) => {
            for name in known_repos().keys() {
                println!("{name}");
            }
            0
        }
        Some(RepoOperation::Register { target }) => register(layout, target, dry_run).await,
        Some(RepoOperation::Sync { names }) => sync(layout, names, dry_run).await,
        Some(RepoOperation::Remove { name }) => remove(layout, name, dry_run).await,
        Some(RepoOperation::Init { dir, name, no_git }) => {
            maintain::init(dir, name.as_deref(), *no_git, dry_run).await
        }
        Some(RepoOperation::Add { manifest, root }) => {
            maintain::add(&root.path, manifest, dry_run).await
        }
        Some(RepoOperation::Update { apps, push, root }) => {
            maintain::update(&root.path, apps, *push, dry_run).await
        }
        Some(RepoOperation::Check {
            format,
            output,
            root,
        }) => maintain::check(&root.path, *format, output.as_deref()).await,
        None => {
            eprintln!("Usage: pandora repo <list|known|register|sync|rm|init|add|check> ...");
            2
        }
    }
}

async fn sync(layout: &RuntimeLayout, names: &[String], dry_run: bool) -> i32 {
    let names = if names.is_empty() || names.iter().any(|name| name == "*") {
        match registered_names(layout).await {
            Ok(names) => names,
            Err(error) => {
                eprintln!("pandora repo: {error}");
                return 1;
            }
        }
    } else if let Some(name) = names.iter().find(|name| !valid_name(name)) {
        eprintln!("pandora repo: invalid repository name '{name}'.");
        return 2;
    } else {
        names.to_vec()
    };

    if names.is_empty() {
        println!("No repositories are registered.");
        return 0;
    }

    let mut failed = false;
    for repo_name in names {
        let path = layout.repos_dir().join(&repo_name);
        if !fs::try_exists(&path).await.unwrap_or(false) {
            eprintln!("pandora repo: repository '{repo_name}' is not registered.");
            failed = true;
            continue;
        }
        if dry_run {
            println!("DRY-RUN: would sync repository '{repo_name}'.");
            continue;
        }
        let task_name = repo_name.clone();
        match tokio::task::spawn_blocking(move || update_repository(&path, &task_name)).await {
            Ok(Ok(true)) => println!("Synced repository '{repo_name}'."),
            Ok(Ok(false)) => println!("Repository '{repo_name}' is already up to date."),
            Ok(Err(error)) => {
                eprintln!("pandora repo: {error}");
                failed = true;
            }
            Err(error) => {
                eprintln!("pandora repo: sync worker failed: {error}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

fn update_repository(path: &Path, name: &str) -> Result<bool, String> {
    let progress = git_progress(format!("Fetching repository '{name}'"));
    let result = update_repository_with_progress(path, &progress);
    match &result {
        Ok(true) => progress.finish_with_message(format!("Synced repository '{name}'")),
        Ok(false) => progress.finish_with_message(format!("Repository '{name}' is up to date")),
        Err(_) => progress.finish_with_message(format!("Could not sync repository '{name}'")),
    }
    result
}

fn update_repository_with_progress(path: &Path, progress: &ProgressBar) -> Result<bool, String> {
    let repo = Repository::open(path)
        .map_err(|error| format!("unable to open repository '{}': {error}", path.display()))?;
    let head = repo
        .head()
        .map_err(|error| format!("unable to read repository HEAD: {error}"))?;
    let head_name = head
        .name()
        .map_err(|error| format!("could not read repository HEAD name: {error}"))?;
    if !head_name.starts_with("refs/heads/") {
        return Err("repository HEAD is detached; check out its tracking branch first".to_string());
    }
    let head_name = head_name.to_owned();
    let upstream_remote = repo.branch_upstream_remote(&head_name).map_err(|error| {
        format!("repository branch '{head_name}' has no upstream remote: {error}")
    })?;
    let remote_name = upstream_remote
        .as_str()
        .map_err(|error| format!("repository upstream remote name is invalid: {error}"))?;
    let upstream_merge = repo.branch_upstream_merge(&head_name).map_err(|error| {
        format!("repository branch '{head_name}' has no upstream branch: {error}")
    })?;
    let remote_branch = upstream_merge
        .as_str()
        .map_err(|error| format!("repository upstream branch name is invalid: {error}"))?;
    let upstream_tracking = repo
        .branch_upstream_name(&head_name)
        .map_err(|error| format!("could not resolve repository upstream branch: {error}"))?;
    let tracking_name = upstream_tracking
        .as_str()
        .map_err(|error| format!("repository tracking branch name is invalid: {error}"))?;
    let refspec = format!("+{remote_branch}:{tracking_name}");

    let mut remote = repo
        .find_remote(remote_name)
        .map_err(|error| format!("unable to open upstream remote '{remote_name}': {error}"))?;
    let mut fetch_options = git_fetch_options(progress);
    remote
        .fetch(&[refspec.as_str()], Some(&mut fetch_options), None)
        .map_err(|error| format!("unable to fetch repository from '{remote_name}': {error}"))?;

    let tracking = repo
        .find_reference(tracking_name)
        .map_err(|error| format!("could not find fetched branch '{tracking_name}': {error}"))?;
    let commit = repo
        .reference_to_annotated_commit(&tracking)
        .map_err(|error| format!("could not read fetched repository commit: {error}"))?;
    let (analysis, _) = repo
        .merge_analysis(&[&commit])
        .map_err(|error| format!("could not compare repository revisions: {error}"))?;
    if analysis.is_up_to_date() {
        return Ok(false);
    }
    if !analysis.is_fast_forward() {
        return Err(format!(
            "repository branch '{head_name}' has diverged from '{remote_branch}'; refusing to merge or discard local commits"
        ));
    }

    let object = repo
        .find_object(commit.id(), None)
        .map_err(|error| format!("could not load fetched repository tree: {error}"))?;
    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_tree(&object, Some(&mut checkout))
        .map_err(|error| format!("could not check out repository update: {error}"))?;
    repo.find_reference(&head_name)
        .map_err(|error| format!("could not open repository branch '{head_name}': {error}"))?
        .set_target(commit.id(), "pandora repo sync")
        .map_err(|error| format!("could not advance repository branch '{head_name}': {error}"))?;
    repo.set_head(&head_name)
        .map_err(|error| format!("could not set repository HEAD to '{head_name}': {error}"))?;
    Ok(true)
}

fn git_fetch_options(progress: &ProgressBar) -> FetchOptions<'static> {
    let callback_progress = progress.clone();
    let mut callbacks = RemoteCallbacks::new();
    callbacks.transfer_progress(move |stats| {
        let total = stats.total_objects() as u64;
        if total > 0 {
            callback_progress.set_length(total);
            callback_progress.set_position(stats.received_objects() as u64);
        }
        callback_progress.set_message(format!(
            "{} objects, {} bytes",
            stats.received_objects(),
            stats.received_bytes()
        ));
        true
    });
    let mut options = FetchOptions::new();
    options.remote_callbacks(callbacks);
    options
}

fn git_progress(message: String) -> ProgressBar {
    let progress = ProgressBar::no_length();
    progress.set_style(
        ProgressStyle::with_template("{spinner:.green} [{bar:40.cyan/blue}] {pos}/{len} {msg}")
            .expect("valid git progress template")
            .progress_chars("=>-"),
    );
    progress.set_message(message);
    progress.enable_steady_tick(Duration::from_millis(100));
    progress
}

async fn list(layout: &RuntimeLayout) -> i32 {
    match registered_names(layout).await {
        Ok(names) if names.is_empty() => println!("No repositories are registered."),
        Ok(names) => {
            for name in names {
                println!("{name}");
            }
        }
        Err(error) => {
            eprintln!("pandora repo: {error}");
            return 1;
        }
    }
    0
}

async fn registered_names(layout: &RuntimeLayout) -> Result<Vec<String>, String> {
    let root = layout.repos_dir();
    let mut entries = match fs::read_dir(&root).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not read {}: {error}", root.display())),
    };

    let mut names = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("could not read {}: {error}", root.display()))?
    {
        if entry
            .file_type()
            .await
            .map_err(|error| format!("could not inspect {}: {error}", entry.path().display()))?
            .is_dir()
        {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

fn looks_like_url(target: &str) -> bool {
    target.contains("://") || target.starts_with("git@") || Path::new(target).is_absolute()
}

/// Clones the repository into a staging directory, then keeps it only if it has
/// `repo.json` and at least one manifest.
async fn register(layout: &RuntimeLayout, target: &str, dry_run: bool) -> i32 {
    let (known_name, url) = if looks_like_url(target) {
        (None, target.to_string())
    } else if !valid_name(target) {
        eprintln!("pandora repo: invalid repository name '{target}'.");
        return 2;
    } else if let Some(url) = known_repos().get(target) {
        (Some(target.to_string()), url.clone())
    } else {
        eprintln!("pandora repo: '{target}' is not a known repository; supply its URL.");
        return 2;
    };
    if let Some(name) = &known_name {
        if fs::try_exists(layout.repos_dir().join(name))
            .await
            .unwrap_or(false)
        {
            eprintln!("pandora repo: repository '{name}' is already registered.");
            return 1;
        }
    }
    if dry_run {
        println!("DRY-RUN: would register the repository at '{url}' if it has {DETAILS_FILE} and manifests.");
        return 0;
    }

    let repos_dir = layout.repos_dir();
    if let Err(error) = fs::create_dir_all(&repos_dir).await {
        eprintln!(
            "pandora repo: could not create {}: {error}",
            repos_dir.display()
        );
        return 1;
    }
    let staging = repos_dir.join(format!(".register-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging).await;
    let clone_url = url.clone();
    let clone_path = staging.clone();
    let cloned = tokio::task::spawn_blocking(move || clone_repository(&clone_url, &clone_path))
        .await
        .unwrap_or_else(|error| Err(format!("clone worker failed: {error}")));
    let result = match cloned {
        Ok(()) => inspect(&staging, known_name.as_deref()).await,
        Err(error) => Err(error),
    };
    let name = match result {
        Ok(name) => name,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging).await;
            eprintln!("pandora repo: refusing '{url}': {error}");
            return 1;
        }
    };
    let destination = repos_dir.join(&name);
    if fs::try_exists(&destination).await.unwrap_or(false) {
        let _ = fs::remove_dir_all(&staging).await;
        eprintln!("pandora repo: repository '{name}' is already registered.");
        return 1;
    }
    if let Err(error) = fs::rename(&staging, &destination).await {
        let _ = fs::remove_dir_all(&staging).await;
        eprintln!("pandora repo: could not register '{name}': {error}");
        return 1;
    }
    println!("Registered repository '{name}'.");
    0
}

/// The repository's name if it has valid details and manifests.
async fn inspect(root: &Path, known_name: Option<&str>) -> Result<String, String> {
    let details = read_details(root).await?;
    let count = manifest_count(root).await;
    if count == 0 {
        return Err(format!("it has no manifests in {MANIFESTS_DIR}/"));
    }
    Ok(known_name.map_or(details.name, str::to_string))
}

pub async fn read_details(root: &Path) -> Result<RepoDetails, String> {
    let path = root.join(DETAILS_FILE);
    let contents = fs::read_to_string(&path)
        .await
        .map_err(|_| format!("it has no {DETAILS_FILE}"))?;
    let details: RepoDetails = serde_json::from_str(contents.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("invalid {DETAILS_FILE}: {error}"))?;
    if !valid_name(&details.name) {
        return Err(format!(
            "{DETAILS_FILE} has an invalid name '{}'",
            details.name
        ));
    }
    Ok(details)
}

pub async fn manifest_count(root: &Path) -> usize {
    let Ok(mut entries) = fs::read_dir(root.join(MANIFESTS_DIR)).await else {
        return 0;
    };
    let mut count = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            count += 1;
        }
    }
    count
}

fn clone_repository(url: &str, path: &Path) -> Result<(), String> {
    let progress = git_progress(format!("Cloning '{url}'"));
    let mut builder = RepoBuilder::new();
    builder.fetch_options(git_fetch_options(&progress));
    let result = builder
        .clone(url, path)
        .map(|_| ())
        .map_err(|error| format!("unable to clone it: {error}"));
    progress.finish_and_clear();
    result
}

async fn remove(layout: &RuntimeLayout, name: &str, dry_run: bool) -> i32 {
    if !valid_name(name) {
        eprintln!("pandora repo: invalid repository name '{name}'.");
        return 2;
    }
    let path = layout.repos_dir().join(name);
    if !fs::try_exists(&path).await.unwrap_or(false) {
        eprintln!("pandora repo: repository '{name}' is not registered.");
        return 1;
    }
    if dry_run {
        println!("DRY-RUN: would remove repository '{name}'.");
        return 0;
    }
    match fs::remove_dir_all(&path).await {
        Ok(()) => {
            println!("Removed repository '{name}'.");
            0
        }
        Err(error) => {
            eprintln!(
                "pandora repo: could not remove '{}': {error}",
                path.display()
            );
            1
        }
    }
}

/// Repository and app names: no separators, no leading dot.
pub fn valid_name(name: &str) -> bool {
    static NAME: OnceLock<Regex> = OnceLock::new();
    NAME.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._+-]*$").expect("valid name regex"))
        .is_match(name)
}

/// `app` or `repo/app`.
pub fn valid_specification(specification: &str) -> bool {
    match specification.split_once('/') {
        Some((repo, app)) => valid_name(repo) && valid_name(app),
        None => valid_name(specification),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_repos_parse_and_include_main() {
        assert!(known_repos().contains_key("main"));
        assert!(!valid_name("../x") && !valid_name(".hidden") && valid_name("7zip"));
    }
}
