//! `pandora cache`: inspect and remove cached downloads.

use crate::cli::commands::{CacheArgs, CacheOperation};
use crate::system::runtime::RuntimeLayout;
use tokio::fs;

use super::selection::*;

pub async fn cache(layout: &RuntimeLayout, args: &CacheArgs, _dry_run: bool) -> i32 {
    match args.operation.as_ref() {
        Some(CacheOperation::Show { app }) => show_cache(layout, app.as_deref()).await,
        None => show_cache(layout, None).await,
    }
}

pub(super) async fn show_cache(layout: &RuntimeLayout, app: Option<&str>) -> i32 {
    if app.is_some_and(|app| app != "*" && !valid_app_name(app)) {
        eprintln!("pandora cache show: invalid app name.");
        return 2;
    }

    let mut entries = match fs::read_dir(&layout.cache_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            println!("The download cache is empty.");
            return 0;
        }
        Err(error) => {
            eprintln!(
                "pandora cache show: could not read {}: {error}",
                layout.cache_dir.display()
            );
            return 1;
        }
    };

    let mut files = Vec::new();
    while let Some(entry) = match entries.next_entry().await {
        Ok(entry) => entry,
        Err(error) => {
            eprintln!("pandora cache show: could not read cache directory: {error}");
            return 1;
        }
    } {
        if !entry.file_type().await.is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let package = name.split('#').next().unwrap_or_default();
        if app.is_some_and(|app| app != "*" && app != package) {
            continue;
        }
        let length = match entry.metadata().await {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                eprintln!(
                    "pandora cache show: could not inspect {}: {error}",
                    entry.path().display()
                );
                return 1;
            }
        };
        files.push((name, length));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let total: u64 = files.iter().map(|(_, length)| length).sum();
    for (name, length) in &files {
        println!("{name}  {length} bytes");
    }
    println!("Total: {} file(s), {total} bytes", files.len());
    0
}

/// Removes cached downloads (`<app>#...`) of the given apps; returns `true` on success.
pub(super) async fn remove_cached_artifacts(
    layout: &RuntimeLayout,
    apps: &[String],
    dry_run: bool,
) -> bool {
    if apps.is_empty() {
        return true;
    }
    let mut entries = match fs::read_dir(&layout.cache_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(error) => {
            eprintln!(
                "pandora update: could not read {}: {error}",
                layout.cache_dir.display()
            );
            return false;
        }
    };

    let mut ok = true;
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => {
                eprintln!("pandora update: could not read the cache directory: {error}");
                return false;
            }
        };
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let package = file_name.split('#').next().unwrap_or_default();
        if !file_name.contains('#') || !apps.iter().any(|app| app == package) {
            continue;
        }
        if dry_run {
            println!("DRY-RUN: would remove cached artifact {file_name}.");
            continue;
        }
        match fs::remove_file(entry.path()).await {
            Ok(()) => println!("Removed cached artifact {file_name}."),
            Err(error) => {
                eprintln!("pandora update: could not remove {file_name}: {error}");
                ok = false;
            }
        }
    }
    ok
}
