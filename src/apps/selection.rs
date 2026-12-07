//! Shared helpers: app selection, installed state, name validation and platform.

use crate::cli::commands::AppSelectionArgs;
use crate::system::runtime::RuntimeLayout;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tokio::fs;

/// The Pandora instance is managed with `pandora self ...`, never as a regular app.
pub(super) const SELF_APP: &str = "pandora";

pub(super) fn valid_manifest_specification(specification: &str) -> bool {
    crate::repos::valid_specification(specification)
}

pub(super) fn selects_all(apps: &[String]) -> bool {
    apps.is_empty() || apps.iter().any(|app| app == "*")
}

pub(super) fn names_self(apps: &[String]) -> bool {
    apps.iter().any(|app| app.eq_ignore_ascii_case(SELF_APP))
}

/// Resolves app names against the apps directory. `*` (or nothing, when `empty_means_all`)
/// selects every installed app except Pandora itself.
pub(super) async fn select_apps(
    layout: &RuntimeLayout,
    args: &AppSelectionArgs,
    empty_means_all: bool,
) -> Result<(PathBuf, Vec<String>), String> {
    let apps_dir = layout
        .apps_dir(args.global)
        .ok_or_else(|| "the global Pandora directory is not configured".to_string())?;
    let select_all =
        args.apps.iter().any(|app| app == "*") || (args.apps.is_empty() && empty_means_all);
    if select_all {
        let mut apps = app_directories(&apps_dir).await?;
        apps.retain(|app| !app.eq_ignore_ascii_case(SELF_APP));
        return Ok((apps_dir, apps));
    }
    if args.apps.is_empty() {
        return Err("specify an app name or '*'".to_string());
    }

    let mut selected = BTreeSet::new();
    for app in &args.apps {
        if !valid_app_name(app) {
            return Err(format!("invalid app name '{app}'"));
        }
        selected.insert(app.clone());
    }
    Ok((apps_dir, selected.into_iter().collect()))
}

/// The version directory `current` points to.
pub(super) async fn installed_version(apps_dir: &Path, app: &str) -> Option<String> {
    fs::canonicalize(apps_dir.join(app).join("current"))
        .await
        .ok()?
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// `repo/app` from the app's `install.json`, so updates follow the repository the app was
/// installed from; the bare name when the repository is unknown.
pub(super) async fn installed_specification(apps_dir: &Path, app: &str) -> String {
    let install_info = apps_dir.join(app).join("current").join("install.json");
    let repo = fs::read_to_string(&install_info)
        .await
        .ok()
        .and_then(|contents| {
            serde_json::from_str::<serde_json::Value>(contents.trim_start_matches('\u{feff}')).ok()
        })
        .and_then(|info| info.get("repo")?.as_str().map(str::to_string))
        .filter(|repo| valid_app_name(repo));
    match repo {
        Some(repo) => format!("{repo}/{app}"),
        None => app.to_string(),
    }
}

pub(super) async fn app_directories(apps_dir: &Path) -> Result<Vec<String>, String> {
    let mut entries = match fs::read_dir(apps_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not read {}: {error}", apps_dir.display())),
    };
    let mut apps = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("could not read {}: {error}", apps_dir.display()))?
    {
        if entry
            .file_type()
            .await
            .map_err(|error| format!("could not inspect {}: {error}", entry.path().display()))?
            .is_dir()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            apps.push(name);
        }
    }
    apps.sort_unstable();
    Ok(apps)
}

pub(super) fn valid_app_name(name: &str) -> bool {
    crate::repos::valid_name(name)
}

pub(super) fn valid_app_spec(specification: &str) -> bool {
    crate::repos::valid_specification(specification)
}
