//! `pandora uninstall` and `pandora cleanup`: remove apps and old versions.

use crate::cli::commands::AppSelectionArgs;
use crate::system::runtime::RuntimeLayout;
use crate::system::scripts::{self, ScriptContext};
use std::path::Path;
use tokio::fs;

use super::selection::*;

pub async fn cleanup(layout: &RuntimeLayout, args: &AppSelectionArgs, dry_run: bool) -> i32 {
    let (apps_dir, selected) = match select_apps(layout, args, true).await {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("pandora cleanup: {error}");
            return 2;
        }
    };
    i32::from(!cleanup_apps(layout, &apps_dir, &selected, args.global, dry_run).await)
}

/// Removes non-current versions; returns `true` when every app was cleaned.
pub(super) async fn cleanup_apps(
    layout: &RuntimeLayout,
    apps_dir: &Path,
    apps: &[String],
    global: bool,
    dry_run: bool,
) -> bool {
    let mut ok = true;
    for app in apps {
        // Versions an alias is pinned to stay until the alias moves.
        let pinned = match super::aliases::pinned_versions(layout, app, global) {
            Ok(pinned) => pinned,
            Err(error) => {
                eprintln!("pandora cleanup: {app}: {error}");
                ok = false;
                continue;
            }
        };
        match cleanup_app(apps_dir, app, &pinned, dry_run).await {
            Ok(removed) => {
                for version in removed {
                    if dry_run {
                        println!("DRY-RUN: would remove {app} {version}.");
                    } else {
                        println!("Removed {app} {version}.");
                    }
                }
            }
            Err(error) => {
                eprintln!("pandora cleanup: {error}");
                ok = false;
            }
        }
    }
    ok
}

pub async fn uninstall(layout: &RuntimeLayout, args: &AppSelectionArgs, dry_run: bool) -> i32 {
    if names_self(&args.apps) {
        eprintln!("pandora uninstall: use 'pandora self uninstall' to remove Pandora itself.");
        return 2;
    }
    let (apps_dir, selected) = match select_apps(layout, args, false).await {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("pandora uninstall: {error}");
            return 2;
        }
    };

    let mut failed = false;
    for app in selected {
        match uninstall_app(layout, &apps_dir, &app, args.global, dry_run).await {
            Ok(()) => {
                if dry_run {
                    println!("DRY-RUN: would uninstall {app}.");
                } else {
                    println!("Uninstalled {app}.");
                }
            }
            Err(error) => {
                eprintln!("pandora uninstall: {error}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

pub(super) async fn uninstall_app(
    layout: &RuntimeLayout,
    apps_dir: &Path,
    app: &str,
    global: bool,
    dry_run: bool,
) -> Result<(), String> {
    let app_dir = apps_dir.join(app);
    if !fs::try_exists(&app_dir)
        .await
        .map_err(|error| format!("could not inspect {}: {error}", app_dir.display()))?
    {
        return Err(format!("app '{app}' is not installed"));
    }

    // Uninstall hooks come from the manifest stored with the installed version.
    let current_dir = app_dir.join("current");
    let manifest_path = current_dir.join("manifest.json");
    let manifest = match fs::read_to_string(&manifest_path).await {
        Ok(contents) => {
            serde_json::from_str::<serde_json::Value>(contents.trim_start_matches('\u{feff}'))
                .map_err(|error| {
                    format!(
                        "{app}: invalid {}: {error}; uninstall scripts cannot be read",
                        manifest_path.display()
                    )
                })?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
        Err(error) => {
            return Err(format!(
                "{app}: could not read {}: {error}",
                manifest_path.display()
            ))
        }
    };
    let version = installed_version(apps_dir, app)
        .await
        .unwrap_or_else(|| "current".to_string());
    let specification = installed_specification(apps_dir, app).await;
    let repo = specification.split_once('/').map(|(repo, _)| repo);
    let version_dir = app_dir.join(&version);
    let context = ScriptContext {
        app,
        version: &version,
        repo,
        dir: &current_dir,
        original_dir: &version_dir,
        persist_dir: layout.pandora_dir.join("persist").join(app),
        global,
        pandora_dir: &layout.pandora_dir,
        cache_dir: &layout.cache_dir,
        architecture: crate::repos::manifest::Arch::host().name(),
    };
    for hook in ["pre_uninstall", "uninstall"] {
        scripts::run_hook(
            hook,
            &scripts::hook_lines(&manifest, hook),
            &context,
            dry_run,
        )
        .await?;
    }

    if !dry_run {
        fs::remove_dir_all(&app_dir)
            .await
            .map_err(|error| format!("could not remove {}: {error}", app_dir.display()))?;
    }
    // Aliases the app held move to another installed app that provides them (the newest
    // version first), or are removed. Persisted data in `persist/<app>` stays.
    // The app is already gone, so an alias problem is reported but does not stop the
    // post_uninstall hook.
    match super::aliases::release(layout, app, global, dry_run) {
        Ok(messages) => {
            for message in messages {
                println!("{message}");
            }
        }
        Err(error) => eprintln!("pandora uninstall: {app}: aliases were not updated: {error}"),
    }

    scripts::run_hook(
        "post_uninstall",
        &scripts::hook_lines(&manifest, "post_uninstall"),
        &context,
        dry_run,
    )
    .await
}

pub(super) async fn cleanup_app(
    apps_dir: &Path,
    app: &str,
    pinned: &[String],
    dry_run: bool,
) -> Result<Vec<String>, String> {
    let app_dir = apps_dir.join(app);
    if !fs::try_exists(&app_dir)
        .await
        .map_err(|error| format!("could not inspect {}: {error}", app_dir.display()))?
    {
        return Err(format!("app '{app}' is not installed"));
    }
    let current = fs::canonicalize(app_dir.join("current")).await.ok();
    let mut entries = fs::read_dir(&app_dir)
        .await
        .map_err(|error| format!("could not read {}: {error}", app_dir.display()))?;
    let mut removed = Vec::new();

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("could not read {}: {error}", app_dir.display()))?
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case("current")
            || pinned.contains(&name)
            || !entry
                .file_type()
                .await
                .map_err(|error| format!("could not inspect {}: {error}", entry.path().display()))?
                .is_dir()
        {
            continue;
        }
        let path = entry.path();
        if let Some(current) = current.as_ref() {
            if fs::canonicalize(&path)
                .await
                .is_ok_and(|resolved| &resolved == current)
            {
                continue;
            }
        }
        if !dry_run {
            fs::remove_dir_all(&path)
                .await
                .map_err(|error| format!("could not remove {}: {error}", path.display()))?;
        }
        removed.push(name);
    }
    Ok(removed)
}
