//! `pandora self ...`: the Pandora instance manages itself here, never as a regular app.

pub mod setup;
pub mod updater;

use crate::cli::commands::{SelfArgs, SelfOperation};
use crate::config;
use crate::system::links;
use crate::system::runtime::RuntimeLayout;
use std::io::{self, BufRead, Write};
use tokio::fs;

pub async fn run(layout: &RuntimeLayout, args: &SelfArgs, dry_run: bool) -> i32 {
    match &args.operation {
        SelfOperation::Config(config_args) => config::run_self(layout, config_args, dry_run).await,
        SelfOperation::Update => report(updater::update(layout, dry_run).await, "update"),
        SelfOperation::Check => report(updater::check(layout, dry_run).await, "check"),
        SelfOperation::Uninstall { yes } => {
            report(uninstall(layout, *yes, dry_run).await, "uninstall")
        }
    }
}

fn report(result: Result<(), String>, operation: &str) -> i32 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("pandora self {operation}: {error}");
            1
        }
    }
}

/// Reverses `pandora init`: the bin link, the PATH entry and `apps/pandora`. Installed apps,
/// repositories, the cache and the configuration are kept.
async fn uninstall(layout: &RuntimeLayout, yes: bool, dry_run: bool) -> Result<(), String> {
    let paths = setup::self_paths(layout)?;
    if !dry_run && !yes && !confirm("Uninstall Pandora's executable, bin link and PATH entry?")? {
        println!("Cancelled.");
        return Ok(());
    }

    match fs::symlink_metadata(&paths.bin_link).await {
        Ok(_) if dry_run => println!("DRY-RUN: would remove {}.", paths.bin_link.display()),
        Ok(_) => {
            links::remove_link(&paths.bin_link).await.map_err(|error| {
                format!("could not remove {}: {error}", paths.bin_link.display())
            })?;
            println!("Removed {}.", paths.bin_link.display());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "could not inspect {}: {error}",
                paths.bin_link.display()
            ))
        }
    }

    setup::unregister_bin_path(&paths.bin_dir, dry_run).await?;

    if fs::try_exists(&paths.app_dir).await.unwrap_or(false) {
        if dry_run {
            println!("DRY-RUN: would remove {}.", paths.app_dir.display());
        } else {
            let running = std::env::current_exe()
                .map_err(|error| format!("could not locate the running executable: {error}"))?;
            let running_inside = match (
                fs::canonicalize(&running).await,
                fs::canonicalize(&paths.app_dir).await,
            ) {
                (Ok(running), Ok(app_dir)) => running.starts_with(app_dir),
                _ => false,
            };
            if running_inside {
                // Windows cannot delete a running executable; self-replace schedules it.
                self_replace::self_delete_outside_path(&paths.app_dir).map_err(|error| {
                    format!("could not schedule removal of the running executable: {error}")
                })?;
            }
            fs::remove_dir_all(&paths.app_dir).await.map_err(|error| {
                format!("could not remove {}: {error}", paths.app_dir.display())
            })?;
            println!("Removed {}.", paths.app_dir.display());
        }
    }

    println!(
        "Installed apps, repositories, cache and configuration were kept in {}.",
        layout.pandora_dir.display()
    );
    Ok(())
}

fn confirm(question: &str) -> Result<bool, String> {
    print!("{question} [y/N] ");
    io::stdout()
        .flush()
        .map_err(|error| format!("could not write prompt: {error}"))?;
    let mut answer = String::new();
    io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|error| format!("could not read answer: {error}"))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
