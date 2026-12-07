//! `pandora alias`: commands that installed apps declare in `provides`, linked into
//! Pandora's `bin` folder so one of several providers (java 17 or 21, python 3.12 or
//! 3.13) answers to the plain name.
//!
//! The choice for each alias is kept in `<root>/aliases.json`:
//! `{ "java": { "app": "temurin21-jdk" } }`, or with `"version": "21.0.2"` to pin one
//! installed version instead of following `current`.
//!
//! - Windows: `bin\<alias>.exe` is a hard link (or copy) of Pandora itself. Started under
//!   that name, Pandora looks the alias up and runs the real program with the same
//!   arguments, so programs keep finding their own DLLs and `.cmd` scripts their folder.
//! - Linux and macOS: `bin/<alias>` is a symbolic link to the program.

use crate::cli::commands::{AliasArgs, AliasOperation};
use crate::system::runtime::RuntimeLayout;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const STORE_FILE: &str = "aliases.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub global: bool,
}

type Store = BTreeMap<String, Choice>;

fn store_path(layout: &RuntimeLayout) -> PathBuf {
    layout.pandora_dir.join(STORE_FILE)
}

fn load(layout: &RuntimeLayout) -> Result<Store, String> {
    let path = store_path(layout);
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|error| format!("{} is not valid: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Store::new()),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn save(layout: &RuntimeLayout, store: &Store) -> Result<(), String> {
    let path = store_path(layout);
    if store.is_empty() {
        return match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("could not remove {}: {error}", path.display()))
            }
            _ => Ok(()),
        };
    }
    let text = serde_json::to_string_pretty(store).expect("aliases serialize");
    fs::write(&path, text + "\n")
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn bin_dir(layout: &RuntimeLayout) -> PathBuf {
    layout.pandora_dir.join("bin")
}

fn link_path(layout: &RuntimeLayout, alias: &str) -> PathBuf {
    bin_dir(layout).join(format!("{alias}{}", std::env::consts::EXE_SUFFIX))
}

/// The installed folder a choice points at: a pinned version or `current`.
fn version_dir(layout: &RuntimeLayout, choice: &Choice) -> Option<PathBuf> {
    let apps = layout.apps_dir(choice.global)?;
    Some(
        apps.join(&choice.app)
            .join(choice.version.as_deref().unwrap_or("current")),
    )
}

/// `provides` of the manifest installed in `version_dir`.
pub fn provides(version_dir: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(version_dir.join("manifest.json"))
        .ok()
        .and_then(|text| {
            serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')).ok()
        })
        .and_then(|manifest| {
            serde_json::from_value::<BTreeMap<String, String>>(manifest.get("provides")?.clone())
                .ok()
        })
        .unwrap_or_default()
}

/// The program `relative` names inside `version_dir`; Windows also tries the usual
/// executable extensions.
fn program(version_dir: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = super::extract::safe_join(version_dir, relative)?;
    let mut candidates = vec![path.clone()];
    // `python3.13` has an "extension" too: append rather than replace, and only skip
    // when the name already ends in an executable extension.
    let executable = path.extension().is_some_and(|extension| {
        ["exe", "cmd", "bat", "com"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    });
    if cfg!(windows) && !executable {
        for extension in ["exe", "cmd", "bat"] {
            let mut candidate = path.clone().into_os_string();
            candidate.push(".");
            candidate.push(extension);
            candidates.push(PathBuf::from(candidate));
        }
    }
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| format!("{} is missing", path.display()))
}

/// The program an alias runs now.
pub fn resolve(layout: &RuntimeLayout, alias: &str) -> Result<PathBuf, String> {
    let store = load(layout)?;
    // Windows names commands case-insensitively: `JAVA` starts `bin\java.exe` as `JAVA.exe`.
    let (alias, choice) = store
        .get_key_value(alias)
        .or_else(|| {
            cfg!(windows)
                .then(|| {
                    store
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case(alias))
                })
                .flatten()
        })
        .ok_or_else(|| format!("'{alias}' is not an alias; see 'pandora alias list'"))?;
    target(layout, alias, choice)
}

fn target(layout: &RuntimeLayout, alias: &str, choice: &Choice) -> Result<PathBuf, String> {
    let dir =
        version_dir(layout, choice).ok_or("the global Pandora directory is not configured")?;
    if !dir.exists() {
        return Err(format!("{} is not installed", label(choice)));
    }
    let relative = provides(&dir)
        .remove(alias)
        .ok_or_else(|| format!("app '{}' does not provide alias '{alias}'", choice.app))?;
    program(&dir, &relative)
}

fn label(choice: &Choice) -> String {
    match &choice.version {
        Some(version) => format!("{}@{version}", choice.app),
        None => choice.app.clone(),
    }
}

fn link(layout: &RuntimeLayout, alias: &str, program: &Path) -> Result<(), String> {
    let path = link_path(layout, alias);
    fs::create_dir_all(bin_dir(layout)).map_err(|error| error.to_string())?;
    if let Err(error) = unlink(layout, alias) {
        // Every `bin\<alias>.exe` is the same dispatcher, which reads `aliases.json` when it
        // starts, so one that is running (and so cannot be replaced) can stay.
        if cfg!(windows) && path.is_file() {
            return Ok(());
        }
        return Err(error);
    }
    #[cfg(windows)]
    {
        let _ = program;
        let pandora = std::env::current_exe()
            .map_err(|error| format!("could not locate Pandora: {error}"))?;
        if fs::hard_link(&pandora, &path).is_err() {
            fs::copy(&pandora, &path)
                .map_err(|error| format!("could not create {}: {error}", path.display()))?;
        }
    }
    #[cfg(unix)]
    {
        // `program` goes through `current` unless the alias is pinned, so updates of the
        // app need no new link.
        std::os::unix::fs::symlink(program, &path)
            .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    }
    Ok(())
}

fn unlink(layout: &RuntimeLayout, alias: &str) -> Result<(), String> {
    let path = link_path(layout, alias);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("could not remove {}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// `bin/pandora` is Pandora itself, so no alias may take that name.
pub fn reserved(alias: &str) -> bool {
    alias.eq_ignore_ascii_case("pandora")
}

/// Points `alias` at an installed app (or one installed version of it).
pub fn use_alias(layout: &RuntimeLayout, alias: &str, choice: Choice) -> Result<(), String> {
    if !crate::repos::valid_name(alias) {
        return Err(format!("'{alias}' is not a valid alias name"));
    }
    if reserved(alias) {
        return Err(format!("'{alias}' is Pandora's own command"));
    }
    let program = target(layout, alias, &choice)?;
    let mut store = load(layout)?;
    // Windows names files case-insensitively: `Java` and `java` would share one link.
    let clash = store
        .keys()
        .find(|name| cfg!(windows) && *name != alias && name.eq_ignore_ascii_case(alias));
    if let Some(other) = clash {
        return Err(format!(
            "'{alias}' and the alias '{other}' would share one command on Windows"
        ));
    }
    link(layout, alias, &program)?;
    store.insert(alias.to_string(), choice);
    save(layout, &store)
}

/// After an install: aliases nobody uses yet go to `app`; taken ones stay and the
/// command to switch is printed.
/// Aliases newly linked are added to `claimed`, so a failed install can undo them.
pub fn claim(
    layout: &RuntimeLayout,
    app: &str,
    global: bool,
    claimed: &mut Vec<String>,
) -> Vec<String> {
    let mut messages = Vec::new();
    let Some(apps) = layout.apps_dir(global) else {
        return messages;
    };
    let store = match load(layout) {
        Ok(store) => store,
        Err(error) => {
            messages.push(format!("Aliases were not linked: {error}"));
            return messages;
        }
    };
    for alias in provides(&apps.join(app).join("current")).into_keys() {
        match store.get(&alias) {
            Some(choice) if choice.app == app && choice.global == global => {
                // Unix links point at the program itself, which the new version may keep
                // somewhere else; Windows dispatchers look it up on every start.
                if cfg!(unix) && choice.version.is_none() {
                    if let Err(error) = target(layout, &alias, choice)
                        .and_then(|program| link(layout, &alias, &program))
                    {
                        messages.push(format!("Alias '{alias}' was not relinked: {error}"));
                    }
                }
            }
            Some(choice) => messages.push(format!(
                "'{alias}' stays on '{}'; run 'pandora alias use {alias} {app}' to switch.",
                label(choice)
            )),
            None => {
                let choice = Choice {
                    app: app.to_string(),
                    version: None,
                    global,
                };
                match use_alias(layout, &alias, choice) {
                    Ok(()) => {
                        messages.push(format!("Alias '{alias}' now runs '{app}'."));
                        claimed.push(alias);
                    }
                    Err(error) => messages.push(format!("Alias '{alias}' was not linked: {error}")),
                }
            }
        }
    }
    messages
}

/// Undoes `claim` after a failed install: removes the aliases it linked.
pub fn unclaim(layout: &RuntimeLayout, claimed: &[String]) -> Result<(), String> {
    if claimed.is_empty() {
        return Ok(());
    }
    let mut store = load(layout)?;
    let mut failed = Vec::new();
    for alias in claimed {
        // Keep going, so the aliases that were removed are also saved as removed.
        match unlink(layout, alias) {
            Ok(()) => {
                store.remove(alias);
            }
            Err(error) => failed.push(error),
        }
    }
    save(layout, &store)?;
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

/// Before `app` is uninstalled: each alias it holds moves to the newest other installed
/// app that provides it, or is removed when there is none.
pub fn release(
    layout: &RuntimeLayout,
    app: &str,
    global: bool,
    dry_run: bool,
) -> Result<Vec<String>, String> {
    let mut store = load(layout)?;
    let held: Vec<String> = store
        .iter()
        .filter(|(_, choice)| choice.app == app && choice.global == global)
        .map(|(alias, _)| alias.clone())
        .collect();
    let mut messages = Vec::new();
    for alias in held {
        match providers(layout, &alias, Some((app, global)))
            .into_iter()
            .next()
        {
            Some((choice, version)) => {
                let shown = format!("{} {version}", choice.app);
                if dry_run {
                    messages.push(format!(
                        "DRY-RUN: would switch alias '{alias}' to '{shown}'."
                    ));
                    continue;
                }
                let switched = target(layout, &alias, &choice)
                    .and_then(|program| link(layout, &alias, &program));
                match switched {
                    Ok(()) => {
                        store.insert(alias.clone(), choice);
                        messages.push(format!("Alias '{alias}' now runs '{shown}'."));
                    }
                    Err(error) => messages.push(format!(
                        "Alias '{alias}' could not be switched to '{shown}': {error}"
                    )),
                }
            }
            None => {
                if dry_run {
                    messages.push(format!("DRY-RUN: would remove alias '{alias}'."));
                    continue;
                }
                match unlink(layout, &alias) {
                    Ok(()) => {
                        store.remove(&alias);
                        messages.push(format!(
                            "Removed alias '{alias}'; no other installed app provides it."
                        ));
                    }
                    Err(error) => {
                        messages.push(format!("Alias '{alias}' could not be removed: {error}"))
                    }
                }
            }
        }
    }
    if !dry_run {
        save(layout, &store)?;
    }
    Ok(messages)
}

/// Installed apps (user and global) providing `alias`, newest version first, leaving out
/// `except`.
fn providers(
    layout: &RuntimeLayout,
    alias: &str,
    except: Option<(&str, bool)>,
) -> Vec<(Choice, String)> {
    let mut found = Vec::new();
    for global in [false, true] {
        let Some(apps) = layout.apps_dir(global) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&apps) else {
            continue;
        };
        for entry in entries.flatten() {
            let app = entry.file_name().to_string_lossy().into_owned();
            if except == Some((app.as_str(), global)) {
                continue;
            }
            let current = entry.path().join("current");
            let Some(relative) = provides(&current).remove(alias) else {
                continue;
            };
            if program(&current, &relative).is_err() {
                continue;
            }
            let version = fs::canonicalize(&current)
                .ok()
                .and_then(|dir| {
                    dir.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            found.push((
                Choice {
                    app,
                    version: None,
                    global,
                },
                version,
            ));
        }
    }
    found.sort_by(|left, right| {
        compare_versions(&right.1, &left.1).then_with(|| left.0.app.cmp(&right.0.app))
    });
    found
}

/// Versions pinned by aliases, which `cleanup` must keep.
/// An unreadable `aliases.json` is an error, so cleanup cannot remove a pinned version.
pub fn pinned_versions(
    layout: &RuntimeLayout,
    app: &str,
    global: bool,
) -> Result<Vec<String>, String> {
    Ok(load(layout)?
        .into_values()
        .filter(|choice| choice.app == app && choice.global == global)
        .filter_map(|choice| choice.version)
        .collect())
}

/// Compares versions part by part, numbers as numbers: 1.10 > 1.9, 21.0.2 > 17.0.12.
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let parts = |version: &str| -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        for character in version.chars() {
            let boundary = current
                .chars()
                .last()
                .is_some_and(|last| last.is_ascii_digit() != character.is_ascii_digit());
            if (!character.is_ascii_alphanumeric() || boundary) && !current.is_empty() {
                parts.push(std::mem::take(&mut current));
            }
            if character.is_ascii_alphanumeric() {
                current.push(character);
            }
        }
        if !current.is_empty() {
            parts.push(current);
        }
        parts
    };
    let (left, right) = (parts(left), parts(right));
    for (a, b) in left.iter().zip(&right) {
        let order = match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            _ => a.cmp(b),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    // One version continues where the other stops: more numbers is newer (3.13.0 >
    // 3.13), a label is a pre-release and older (2.0.0-rc1 < 2.0.0).
    let shorter = left.len().min(right.len());
    match (left.get(shorter), right.get(shorter)) {
        (Some(extra), None) if extra.parse::<u64>().is_err() => Ordering::Less,
        (None, Some(extra)) if extra.parse::<u64>().is_err() => Ordering::Greater,
        _ => left.len().cmp(&right.len()),
    }
}

/// When Pandora runs as `bin\<alias>.exe`, runs the alias's program instead and returns
/// its exit code. `None` when this is a normal Pandora start.
pub fn dispatch() -> Option<i32> {
    let exe = std::env::current_exe().ok()?;
    let alias = exe.file_stem()?.to_string_lossy().into_owned();
    if alias.eq_ignore_ascii_case("pandora") {
        return None;
    }
    let layout = RuntimeLayout::discover();
    let in_bin = match (
        fs::canonicalize(exe.parent()?),
        fs::canonicalize(bin_dir(&layout)),
    ) {
        (Ok(parent), Ok(bin)) => parent == bin,
        _ => false,
    };
    if !in_bin {
        return None;
    }
    let program = match resolve(&layout, &alias) {
        Ok(program) => program,
        Err(error) => {
            eprintln!("pandora: alias '{alias}': {error}");
            return Some(1);
        }
    };
    // Ctrl+C and Ctrl+Break reach the program too; while these listeners live, Pandora
    // ignores them and waits for the program's own exit code instead of returning early.
    #[cfg(windows)]
    let _console_events = (
        tokio::signal::windows::ctrl_c().ok(),
        tokio::signal::windows::ctrl_break().ok(),
    );
    match std::process::Command::new(&program)
        .args(std::env::args_os().skip(1))
        .status()
    {
        Ok(status) => Some(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!(
                "pandora: alias '{alias}': could not run {}: {error}",
                program.display()
            );
            Some(1)
        }
    }
}

// ---------------------------------------------------------------------------------------
// `pandora alias use | list | rm`

pub async fn run(layout: &RuntimeLayout, args: &AliasArgs, dry_run: bool) -> i32 {
    let result = match &args.operation {
        None | Some(AliasOperation::List { alias: None }) => list(layout),
        Some(AliasOperation::List { alias: Some(alias) }) => list_providers(layout, alias),
        Some(AliasOperation::Use {
            alias,
            app,
            all,
            global,
        }) => use_command(layout, alias, app, *all, *global, dry_run),
        Some(AliasOperation::Rm { alias }) => remove(layout, alias, dry_run),
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("pandora alias: {error}");
            1
        }
    }
}

fn use_command(
    layout: &RuntimeLayout,
    alias: &str,
    app: &str,
    all: bool,
    global: bool,
    dry_run: bool,
) -> Result<(), String> {
    let (name, version) = match app.split_once('@') {
        Some((name, version)) => (name, Some(version.to_string())),
        None => (app, None),
    };
    if !crate::repos::valid_name(name)
        || version
            .as_deref()
            .is_some_and(|version| !crate::repos::valid_name(version))
    {
        return Err(format!("invalid app '{app}'"));
    }
    let choice = Choice {
        app: name.to_string(),
        version,
        global,
    };
    let aliases: Vec<String> = if all {
        let dir =
            version_dir(layout, &choice).ok_or("the global Pandora directory is not configured")?;
        if !dir.exists() {
            return Err(format!("{} is not installed", label(&choice)));
        }
        let mut aliases: Vec<String> = provides(&dir).into_keys().collect();
        if !aliases.contains(&alias.to_string()) {
            return Err(format!("app '{name}' does not provide alias '{alias}'"));
        }
        aliases.sort();
        aliases
    } else {
        vec![alias.to_string()]
    };
    for alias in aliases {
        if dry_run {
            target(layout, &alias, &choice)?;
            println!(
                "DRY-RUN: would point alias '{alias}' at '{}'.",
                label(&choice)
            );
            continue;
        }
        use_alias(layout, &alias, choice.clone())?;
        println!("Alias '{alias}' now runs '{}'.", label(&choice));
    }
    Ok(())
}

fn list(layout: &RuntimeLayout) -> Result<(), String> {
    let store = load(layout)?;
    if store.is_empty() {
        println!("No aliases are set.");
        return Ok(());
    }
    for (alias, choice) in &store {
        match target(layout, alias, choice) {
            Ok(program) => println!("{alias} -> {} ({})", label(choice), program.display()),
            Err(error) => println!("{alias} -> {} (broken: {error})", label(choice)),
        }
    }
    Ok(())
}

fn list_providers(layout: &RuntimeLayout, alias: &str) -> Result<(), String> {
    let active = load(layout)?.remove(alias);
    let providers = providers(layout, alias, None);
    if providers.is_empty() {
        println!("No installed app provides '{alias}'.");
        return Ok(());
    }
    for (choice, version) in providers {
        let marker = if active
            .as_ref()
            .is_some_and(|active| active.app == choice.app && active.global == choice.global)
        {
            "*"
        } else {
            " "
        };
        println!(
            "{marker} {} {version}{}",
            choice.app,
            if choice.global { " (global)" } else { "" }
        );
    }
    if let Some(Choice {
        version: Some(version),
        app,
        ..
    }) = active
    {
        println!("'{alias}' is pinned to {app}@{version}.");
    }
    Ok(())
}

fn remove(layout: &RuntimeLayout, alias: &str, dry_run: bool) -> Result<(), String> {
    let mut store = load(layout)?;
    if !store.contains_key(alias) {
        return Err(format!("'{alias}' is not an alias"));
    }
    if dry_run {
        println!("DRY-RUN: would remove alias '{alias}'.");
        return Ok(());
    }
    unlink(layout, alias)?;
    store.remove(alias);
    save(layout, &store)?;
    println!("Removed alias '{alias}'.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(compare_versions("21.0.2", "17.0.12"), Ordering::Greater);
        assert_eq!(compare_versions("1.10", "1.9"), Ordering::Greater);
        assert_eq!(compare_versions("3.13.0", "3.13"), Ordering::Greater);
        assert_eq!(compare_versions("2.0.0-rc1", "2.0.0"), Ordering::Less);
        assert_eq!(compare_versions("1.0", "1.0"), Ordering::Equal);
    }
}
