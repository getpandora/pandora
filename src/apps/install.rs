//! `pandora install`, `pandora update` and `pandora check`: plan and run the install queue.

use crate::cli::commands::{AppSelectionArgs, InstallArgs, OptionalAppsArgs, UpdateArgs};
use crate::system::runtime::RuntimeLayout;
use crate::system::scripts;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;
use tokio::task::{Id as TaskId, JoinSet};

use super::cache::*;
use super::download::*;
use super::selection::*;
use super::uninstall::*;

pub async fn install(layout: &RuntimeLayout, args: &InstallArgs, dry_run: bool) -> i32 {
    if args.apps.is_empty() {
        eprintln!("Usage: pandora install <app> [app ...]");
        return 2;
    }

    if args.apps.iter().any(|app| app == "*") {
        eprintln!("pandora install: '*' is not supported; name the app or apps to install.");
        return 2;
    }

    if let Some(app) = args.apps.iter().find(|app| !valid_app_spec(app)) {
        eprintln!("pandora install: invalid app name '{app}'.");
        return 2;
    }
    if args
        .apps
        .iter()
        .any(|app| app_label(app).eq_ignore_ascii_case(SELF_APP))
    {
        eprintln!("pandora install: Pandora installs itself with 'pandora init'.");
        return 2;
    }

    run_install_actions(
        layout,
        &args.apps,
        args.global,
        InstallAction::Install,
        dry_run,
    )
    .await
    .0
}

pub async fn update(layout: &RuntimeLayout, args: &UpdateArgs, dry_run: bool) -> i32 {
    if names_self(&args.apps) {
        eprintln!("pandora update: use 'pandora self update' to update Pandora itself.");
        return 2;
    }
    let selection = args.selection();
    let select_all = selects_all(&selection.apps);
    let (apps_dir, selected) = match select_apps(layout, &selection, true).await {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("pandora update: {error}");
            return 2;
        }
    };

    if select_all {
        if let Err(error) = crate::self_manage::updater::update(layout, dry_run).await {
            eprintln!("pandora update: self update failed: {error}");
            return 1;
        }
    }
    if selected.is_empty() {
        return 0;
    }

    // Update each app from the repository it was installed from.
    let mut specifications = Vec::with_capacity(selected.len());
    for app in &selected {
        specifications.push(installed_specification(&apps_dir, app).await);
    }
    let (mut status, succeeded) = run_install_actions(
        layout,
        &specifications,
        args.global,
        InstallAction::Update,
        dry_run,
    )
    .await;

    if args.cleanup && !cleanup_apps(layout, &apps_dir, &succeeded, args.global, dry_run).await {
        status = 1;
    }
    if args.rm_cache && !remove_cached_artifacts(layout, &succeeded, dry_run).await {
        status = 1;
    }
    status
}

pub async fn check(layout: &RuntimeLayout, args: &OptionalAppsArgs, dry_run: bool) -> i32 {
    let mut status = 0;
    if let Err(error) = crate::self_manage::updater::check(layout, dry_run).await {
        eprintln!("pandora check: self check failed: {error}");
        status = 1;
    }
    if names_self(&args.apps) {
        return status;
    }

    let selection = AppSelectionArgs {
        apps: args.apps.clone(),
        global: args.global,
    };
    let (apps_dir, selected) = match select_apps(layout, &selection, true).await {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("pandora check: {error}");
            return 2;
        }
    };

    let mut outdated = Vec::new();
    for app in &selected {
        let Some(installed) = installed_version(&apps_dir, app).await else {
            eprintln!("pandora check: app '{app}' has no current version.");
            status = 1;
            continue;
        };
        let specification = installed_specification(&apps_dir, app).await;
        match crate::repos::manifests::load_manifest(layout, &specification).await {
            Ok(manifest) => {
                let available = manifest
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if available != installed {
                    outdated.push((app.clone(), installed, available, specification));
                }
            }
            Err(error) => {
                eprintln!("pandora check: {app}: {error}");
                status = 1;
            }
        }
    }

    if outdated.is_empty() {
        println!("All checked apps are up to date.");
        return status;
    }
    let width = outdated
        .iter()
        .map(|(app, ..)| app.len())
        .max()
        .unwrap_or(3)
        .max(3);
    println!(
        "{:<width$}  {:<14}  {:<14}  SOURCE",
        "APP", "INSTALLED", "AVAILABLE"
    );
    for (app, installed, available, source) in outdated {
        println!("{app:<width$}  {installed:<14}  {available:<14}  {source}");
    }
    status
}

#[derive(Clone, Copy)]
pub(super) enum InstallAction {
    Install,
    Update,
}

impl InstallAction {
    fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
        }
    }
}

pub(super) struct InstallPlan {
    version: String,
    artifact_count: usize,
    up_to_date: bool,
    hooks: Vec<&'static str>,
}

/// Everything that can be decided without downloading: manifest, URLs and hashes, the
/// installed state, the platform, and which script hooks will run.
pub(super) async fn inspect_install_plan(
    layout: &RuntimeLayout,
    specification: &str,
    global: bool,
    action: InstallAction,
) -> Result<InstallPlan, String> {
    let (version, artifact_count) = inspect_download_plan(layout, specification).await?;
    let manifest = crate::repos::manifests::load_manifest(layout, specification).await?;
    let app = app_label(specification);
    let apps_dir = layout
        .apps_dir(global)
        .ok_or_else(|| "the global Pandora directory is not configured".to_string())?;
    let app_dir = apps_dir.join(app);
    let installed = fs::try_exists(&app_dir)
        .await
        .map_err(|error| format!("could not inspect {}: {error}", app_dir.display()))?;
    match (action, installed) {
        (InstallAction::Install, true) => return Err(format!("app '{app}' is already installed")),
        (InstallAction::Update, false) => return Err(format!("app '{app}' is not installed")),
        _ => {}
    }
    let up_to_date = matches!(action, InstallAction::Update)
        && installed_version(&apps_dir, app).await.as_deref() == Some(version.as_str());
    let platform = crate::repos::manifest::Platform::host();
    // TODO: TBD (D.S.) 2026-12-07 Allow Linux and macOS once the install transaction is tested there (extraction, symbolic links, executable bits, scripts under /bin/bash on Linux and /bin/zsh on macOS); then drop this check and the `ignore` on the install and alias tests.
    if !up_to_date && platform != crate::repos::manifest::Platform::Windows {
        return Err(format!(
            "native {platform} install actions are not implemented yet"
        ));
    }
    let hooks = install_hooks(&manifest)
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(hook, _)| hook)
        .collect();
    Ok(InstallPlan {
        version,
        artifact_count,
        up_to_date,
        hooks,
    })
}

/// Install-time hooks in execution order.
pub(super) fn install_hooks(manifest: &serde_json::Value) -> Vec<(&'static str, Vec<String>)> {
    ["pre_install", "install", "post_install"]
        .into_iter()
        .map(|hook| (hook, scripts::hook_lines(manifest, hook)))
        .collect()
}

/// Preflights every app, then downloads the ones that passed concurrently and installs them
/// one by one. Returns the exit status and the apps that ended up current (installed,
/// updated or already up to date).
pub(super) async fn run_install_actions(
    layout: &RuntimeLayout,
    apps: &[String],
    global: bool,
    action: InstallAction,
    dry_run: bool,
) -> (i32, Vec<String>) {
    let config = match crate::config::queue_settings(layout).await {
        Ok(config) => config,
        Err(error) => {
            eprintln!("pandora {}: {error}", action.name());
            return (2, Vec::new());
        }
    };
    let progress = MultiProgress::new();
    for specification in apps {
        queue_line(
            &progress,
            format!("🟠 {} queued...", app_label(specification)),
        );
    }

    let mut failures = Vec::new();
    let mut succeeded = Vec::new();
    let mut queued = Vec::new();
    for (index, specification) in apps.iter().enumerate() {
        if failures.len() >= config.failure_limit {
            let remaining = queued
                .iter()
                .chain(&apps[index..])
                .cloned()
                .collect::<Vec<_>>();
            cancel_remaining(&progress, &remaining, &failures, config.failure_limit);
            print_install_failures(&failures);
            return (1, succeeded);
        }
        let app = app_label(specification).to_string();
        match inspect_install_plan(layout, specification, global, action).await {
            Ok(plan) if plan.up_to_date => {
                queue_line(
                    &progress,
                    format!("✅ {app} already up to date ({})", plan.version),
                );
                succeeded.push(app);
            }
            Ok(plan) if dry_run => {
                let hooks = if plan.hooks.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", running {} with {}",
                        plan.hooks.join(", "),
                        scripts::shell_name()
                    )
                };
                queue_line(
                    &progress,
                    format!(
                        "DRY-RUN: would download {} artifact(s), then {} {app} {}{hooks}.",
                        plan.artifact_count,
                        action.name(),
                        plan.version
                    ),
                );
                succeeded.push(app);
            }
            Ok(_) => queued.push(specification.clone()),
            Err(reason) => {
                queue_line(&progress, format!("🛑 {app} {reason}"));
                failures.push(InstallFailure { app, reason });
            }
        }
    }
    if dry_run || queued.is_empty() || failures.len() >= config.failure_limit {
        if failures.len() >= config.failure_limit {
            cancel_remaining(&progress, &queued, &failures, config.failure_limit);
        }
        print_install_failures(&failures);
        return (i32::from(!failures.is_empty()), succeeded);
    }
    let apps = queued.as_slice();

    let mut results: Vec<Option<Result<Vec<PathBuf>, String>>> =
        std::iter::repeat_with(|| None).take(apps.len()).collect();
    let mut tasks = JoinSet::new();
    let mut task_apps: HashMap<TaskId, (usize, String)> = HashMap::new();
    let mut next = 0usize;

    while next < apps.len() || !tasks.is_empty() {
        while next < apps.len()
            && tasks.len() < config.download_concurrency
            && failures.len() < config.failure_limit
        {
            let index = next;
            let specification = apps[index].clone();
            let app = app_label(&specification).to_string();
            let layout = layout.clone();
            let download_progress = progress.clone();
            let task = tasks.spawn(async move {
                let result =
                    download_manifest(&layout, &specification, Some(download_progress)).await;
                (index, app, result)
            });
            task_apps.insert(task.id(), (index, app_label(&apps[index]).to_string()));
            next += 1;
        }

        let Some(joined) = tasks.join_next_with_id().await else {
            break;
        };
        match joined {
            Ok((id, (index, app, Ok(artifacts)))) => {
                task_apps.remove(&id);
                queue_line(&progress, format!("⚡{app} waiting..."));
                results[index] = Some(Ok(artifacts));
            }
            Ok((id, (index, app, Err(reason)))) => {
                task_apps.remove(&id);
                queue_line(&progress, format!("🛑 {app} {reason}"));
                failures.push(InstallFailure { app, reason });
                results[index] = Some(Err(String::new()));
            }
            Err(error) => {
                let (index, app) = task_apps
                    .remove(&error.id())
                    .unwrap_or((usize::MAX, "download worker".to_string()));
                let reason = format!("download task failed: {error}");
                queue_line(&progress, format!("🛑 {app} {reason}"));
                failures.push(InstallFailure {
                    app: app.clone(),
                    reason,
                });
                if index < results.len() {
                    results[index] = Some(Err(String::new()));
                }
            }
        }

        if failures.len() >= config.failure_limit && !tasks.is_empty() {
            tasks.abort_all();
            while let Some(joined) = tasks.join_next_with_id().await {
                if let Err(error) = joined {
                    task_apps.remove(&error.id());
                }
            }
            break;
        }
    }

    let mut post_install_notes = Vec::new();
    for (index, specification) in apps.iter().enumerate() {
        if failures.len() >= config.failure_limit {
            let remaining = (index..apps.len())
                .filter(|remaining| !matches!(results[*remaining], Some(Err(_))))
                .map(|remaining| apps[remaining].clone())
                .collect::<Vec<_>>();
            cancel_remaining(&progress, &remaining, &failures, config.failure_limit);
            break;
        }

        let artifacts = match results[index].take() {
            Some(Ok(artifacts)) => artifacts,
            Some(Err(_)) => continue,
            None => {
                queue_line(
                    &progress,
                    format!(
                        "🛑 {} cancelled after reaching the failure limit",
                        app_label(specification)
                    ),
                );
                continue;
            }
        };

        let app = app_label(specification);
        let spinner = install_spinner(&progress, app);
        match do_install(layout, specification, global, action, &artifacts).await {
            Ok(notes) => {
                spinner.finish_and_clear();
                queue_line(&progress, format!("✅ {app} Done..."));
                if !notes.is_empty() {
                    post_install_notes.push((app.to_string(), notes));
                }
                succeeded.push(app.to_string());
            }
            Err(reason) => {
                spinner.finish_and_clear();
                queue_line(&progress, format!("🛑 {app} {reason}"));
                failures.push(InstallFailure {
                    app: app.to_string(),
                    reason,
                });
            }
        }
    }

    for (app, notes) in post_install_notes {
        println!("--- {app} Message ---");
        println!("{}", notes.join("\n"));
        println!("--- {app} Message END ---");
    }
    print_install_failures(&failures);
    (i32::from(!failures.is_empty()), succeeded)
}

pub(super) fn cancel_remaining(
    progress: &MultiProgress,
    remaining: &[String],
    failures: &[InstallFailure],
    failure_limit: usize,
) {
    for specification in remaining {
        queue_line(
            progress,
            format!(
                "🛑 {} cancelled after reaching the failure limit",
                app_label(specification)
            ),
        );
    }
    queue_line(
        progress,
        format!(
            "Stopped after {} failures (limit {failure_limit}).",
            failures.len()
        ),
    );
}

pub(super) async fn do_install(
    layout: &RuntimeLayout,
    specification: &str,
    global: bool,
    action: InstallAction,
    artifacts: &[PathBuf],
) -> Result<Vec<String>, String> {
    // Preflight (manifest, URLs, hashes, installed state, platform) already ran in
    // `inspect_install_plan`; this is the transaction for one downloaded app.
    // TODO: TBD (D.S.) 2026-11-15 For update, sync the selected repository before resolving the latest manifest; resolve transitive depends before installing the requested app.
    let manifest_path = crate::repos::manifests::find_manifest(layout, specification).await?;
    let manifest = crate::repos::manifests::read_json(&manifest_path).await?;
    let (_, version, url, _) = resolve_download(layout, specification).await?;
    let app = app_label(specification);
    // `repos/<repo>/manifests/<app>.json`; workspace manifests have no repository.
    let repo = manifest_path
        .parent()
        .filter(|dir| dir.file_name().is_some_and(|name| name == "manifests"))
        .and_then(|dir| dir.parent())
        .and_then(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let apps_dir = layout
        .apps_dir(global)
        .ok_or_else(|| "the global Pandora directory is not configured".to_string())?;
    // `current` is the link to the active version, so no version folder may take its name.
    if version.eq_ignore_ascii_case("current") {
        return Err(format!("{app}: 'current' cannot be used as a version"));
    }
    let app_dir = apps_dir.join(app);
    let version_dir = app_dir.join(&version);
    let current = app_dir.join("current");
    let previous = fs::canonicalize(&current).await.ok();
    let artifact = artifacts
        .first()
        .ok_or_else(|| format!("no artifact was downloaded for '{app}'"))?;
    if fs::try_exists(&version_dir).await.unwrap_or(false) {
        return Err(format!(
            "{} already exists; remove it or run 'pandora cleanup {app}'",
            version_dir.display()
        ));
    }
    let app_dir_existed = fs::try_exists(&app_dir).await.unwrap_or(false);

    let transaction = Transaction {
        app_dir: &app_dir,
        app_dir_existed,
        version_dir: &version_dir,
        current: &current,
        previous: previous.as_deref(),
    };
    let mut claimed = Vec::new();
    let result = async {
        // 1. Extract (`apps::extract` recognizes the format from the file itself).
        let file_name = url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let (source, target) = (artifact.clone(), version_dir.clone());
        tokio::task::spawn_blocking(move || super::extract::extract(&source, &file_name, &target))
            .await
            .map_err(|error| format!("extraction stopped: {error}"))??;

        // 2. pre_install and install run in the new version folder.
        let architecture = crate::repos::manifest::Arch::host().name();
        let context = scripts::ScriptContext {
            app,
            version: &version,
            repo: repo.as_deref(),
            dir: &version_dir,
            original_dir: &version_dir,
            persist_dir: layout.pandora_dir.join("persist").join(app),
            global,
            pandora_dir: &layout.pandora_dir,
            cache_dir: &layout.cache_dir,
            architecture,
        };
        for hook in ["pre_install", "install"] {
            scripts::run_hook(hook, &scripts::hook_lines(&manifest, hook), &context, false).await?;
        }

        // 3. Record where the app came from, then make this version current.
        let info = serde_json::json!({ "repo": repo, "architecture": architecture });
        write_json(&version_dir.join("install.json"), &info).await?;
        write_json(&version_dir.join("manifest.json"), &manifest).await?;
        crate::system::links::ensure_link(
            &current,
            &version_dir,
            crate::system::links::LinkKind::Directory,
            false,
        )
        .await?;

        // 4. Commands the app provides go to it unless another app already has them.
        for message in super::aliases::claim(layout, app, global, &mut claimed) {
            println!("{message}");
        }

        // 5. post_install sees the app as installed.
        let context = scripts::ScriptContext {
            dir: &current,
            ..context
        };
        scripts::run_hook(
            "post_install",
            &scripts::hook_lines(&manifest, "post_install"),
            &context,
            false,
        )
        .await
    }
    .await;

    if let Err(error) = result {
        transaction.roll_back().await;
        // Aliases this install claimed (on a first install or for a command the new
        // version adds) would point at a version that is gone; give them back.
        if let Err(alias_error) = super::aliases::unclaim(layout, &claimed) {
            eprintln!(
                "pandora {}: {app}: aliases were not restored: {alias_error}",
                action.name()
            );
        }
        return Err(format!("{} failed: {error}", action.name()));
    }
    // `notes` is the user-facing message printed after the queue.
    Ok(scripts::script_lines(manifest.get("notes")))
}

/// What an install changes, so a failure can put everything back.
struct Transaction<'a> {
    app_dir: &'a Path,
    app_dir_existed: bool,
    version_dir: &'a Path,
    current: &'a Path,
    previous: Option<&'a Path>,
}

impl Transaction<'_> {
    async fn roll_back(&self) {
        use crate::system::links;
        match self.previous {
            Some(previous) => {
                let _ =
                    links::ensure_link(self.current, previous, links::LinkKind::Directory, false)
                        .await;
            }
            None => {
                let _ = links::remove_link(self.current).await;
            }
        }
        let _ = fs::remove_dir_all(self.version_dir).await;
        if !self.app_dir_existed {
            let _ = fs::remove_dir_all(self.app_dir).await;
        }
    }
}

async fn write_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).expect("JSON values serialize");
    fs::write(path, text + "\n")
        .await
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

pub(super) struct InstallFailure {
    app: String,
    reason: String,
}

/// Status lines go above the live progress bars on a terminal. When output is redirected
/// (CI, logs, pipes) the bars are hidden and `MultiProgress::println` drops the text, so
/// print it directly instead.
pub(super) fn queue_line(progress: &MultiProgress, message: String) {
    if progress.is_hidden() {
        println!("{message}");
    } else {
        let _ = progress.println(message);
    }
}

pub(super) fn app_label(specification: &str) -> &str {
    specification.rsplit('/').next().unwrap_or(specification)
}

pub(super) fn install_spinner(progress: &MultiProgress, app: &str) -> ProgressBar {
    let spinner = progress.add(ProgressBar::new_spinner());
    spinner.set_style(
        ProgressStyle::with_template("{spinner} {msg}")
            .expect("valid install spinner template")
            .tick_strings(&["⏳", "⌛"]),
    );
    spinner.set_message(format!("{app} Installing..."));
    spinner.enable_steady_tick(Duration::from_secs(2));
    spinner
}

pub(super) fn print_install_failures(failures: &[InstallFailure]) {
    match failures {
        [] => {}
        [failure] => println!("Fail to installing {}: {}", failure.app, failure.reason),
        failures => {
            println!("Fail to installing apps:");
            for failure in failures {
                println!("- {}: {}", failure.app, failure.reason);
            }
        }
    }
}
