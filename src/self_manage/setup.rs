use crate::config;
use crate::system::links::{self, LinkKind};
use crate::system::runtime::RuntimeLayout;
use std::env;
#[cfg(unix)]
use std::io;
use std::path::{Path, PathBuf};
use tokio::fs;

pub async fn run(layout: &RuntimeLayout, dry_run: bool) -> i32 {
    if let Err(error) = config::initialize(layout, dry_run).await {
        eprintln!("pandora init: {error}");
        return 1;
    }

    let Some(apps_dir) = layout.apps_dir(false) else {
        eprintln!("pandora init: the local Pandora directory is not configured.");
        return 1;
    };
    let bin_dir = layout.pandora_dir.join("bin");
    let directories = [
        layout.pandora_dir.clone(),
        layout.cache_dir.clone(),
        layout.repos_dir(),
        apps_dir.clone(),
        bin_dir.clone(),
    ];
    for directory in directories {
        match ensure_directory(&directory, dry_run).await {
            Ok(()) => {}
            Err(error) => {
                eprintln!("pandora init: {error}");
                return 1;
            }
        }
    }

    if let Err(error) = install_self(layout, dry_run).await {
        eprintln!("pandora init: {error}");
        return 1;
    }
    if let Err(error) = register_bin_path(&bin_dir, dry_run).await {
        eprintln!("pandora init: {error}");
        return 1;
    }

    if dry_run {
        println!("DRY-RUN: Pandora initialization plan is ready.");
    } else {
        println!("Pandora initialization is complete.");
    }
    0
}

async fn ensure_directory(path: &Path, dry_run: bool) -> Result<(), String> {
    match fs::try_exists(path)
        .await
        .map_err(|error| format!("could not inspect {}: {error}", path.display()))?
    {
        true => Ok(()),
        false if dry_run => {
            println!("DRY-RUN: would create directory {}.", path.display());
            Ok(())
        }
        false => fs::create_dir_all(path)
            .await
            .map_err(|error| format!("could not create {}: {error}", path.display())),
    }
}

/// Paths that make up the installed Pandora instance.
pub struct SelfPaths {
    pub app_dir: PathBuf,
    pub version_dir: PathBuf,
    pub versioned_executable: PathBuf,
    pub current_link: PathBuf,
    pub bin_link: PathBuf,
    pub bin_dir: PathBuf,
}

pub fn self_paths(layout: &RuntimeLayout) -> Result<SelfPaths, String> {
    let apps_dir = layout
        .apps_dir(false)
        .ok_or_else(|| "the local Pandora directory is not configured".to_string())?;
    let executable_name = if cfg!(windows) {
        "pandora.exe"
    } else {
        "pandora"
    };
    let app_dir = apps_dir.join("pandora");
    let version_dir = app_dir.join(env!("CARGO_PKG_VERSION"));
    let bin_dir = layout.pandora_dir.join("bin");
    Ok(SelfPaths {
        versioned_executable: version_dir.join(executable_name),
        current_link: app_dir.join("current"),
        bin_link: bin_dir.join(executable_name),
        app_dir,
        version_dir,
        bin_dir,
    })
}

async fn install_self(layout: &RuntimeLayout, dry_run: bool) -> Result<(), String> {
    let source = env::current_exe()
        .map_err(|error| format!("could not locate the running Pandora executable: {error}"))?;
    let paths = self_paths(layout)?;

    if dry_run {
        println!(
            "DRY-RUN: would copy {} to {}.",
            source.display(),
            paths.versioned_executable.display()
        );
    } else {
        fs::create_dir_all(&paths.version_dir)
            .await
            .map_err(|error| {
                format!("could not create {}: {error}", paths.version_dir.display())
            })?;
        if !links::same_path(&source, &paths.versioned_executable).await {
            fs::copy(&source, &paths.versioned_executable)
                .await
                .map_err(|error| {
                    format!(
                        "could not copy {} to {}: {error}",
                        source.display(),
                        paths.versioned_executable.display()
                    )
                })?;
        }
        println!(
            "Installed Pandora executable at {}.",
            paths.versioned_executable.display()
        );
    }

    links::ensure_link(
        &paths.current_link,
        &paths.version_dir,
        LinkKind::Directory,
        dry_run,
    )
    .await?;
    // On Windows the bin entry targets the versioned file: a hard-link fallback would
    // otherwise pin whichever version `current` pointed to when it was created.
    let bin_target = if cfg!(windows) {
        paths.versioned_executable.clone()
    } else {
        paths
            .current_link
            .join(paths.versioned_executable.file_name().unwrap_or_default())
    };
    links::ensure_link(&paths.bin_link, &bin_target, LinkKind::File, dry_run).await?;
    Ok(())
}

async fn register_bin_path(bin_dir: &Path, dry_run: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        register_windows_path(bin_dir, dry_run)
    }
    #[cfg(unix)]
    {
        register_unix_path(bin_dir, dry_run).await
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (bin_dir, dry_run);
        Err("PATH registration is not implemented for this platform".to_string())
    }
}

/// `dir` relative to the user's home, if it is inside it.
fn home_relative(dir: &Path) -> Option<PathBuf> {
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    dir.strip_prefix(PathBuf::from(home))
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

// ------------------------------------------------------------------ Windows: user PATH

/// The entry written to the user's own PATH (`HKCU\Environment`), with
/// `%USERPROFILE%` when the bin folder is inside the user profile.
#[cfg(windows)]
fn windows_path_entry(bin_dir: &Path) -> String {
    match home_relative(bin_dir) {
        Some(relative) => format!("%USERPROFILE%\\{}", relative.display()),
        None => bin_dir.display().to_string(),
    }
}

/// Whether one PATH entry names `bin_dir`, written literally or with `%USERPROFILE%`.
#[cfg(windows)]
fn names_bin_dir(entry: &str, bin_dir: &Path) -> bool {
    let entry = normalize_path(entry);
    entry == normalize_path(&bin_dir.to_string_lossy())
        || entry == normalize_path(&windows_path_entry(bin_dir))
}

#[cfg(windows)]
fn user_path() -> Result<String, String> {
    windows_env::get("PATH")
        .map(Option::unwrap_or_default)
        .map_err(|error| format!("could not read the user PATH: {error}"))
}

#[cfg(windows)]
fn register_windows_path(bin_dir: &Path, dry_run: bool) -> Result<(), String> {
    let entry = windows_path_entry(bin_dir);
    let current = user_path()?;
    if current
        .split(';')
        .any(|existing| names_bin_dir(existing, bin_dir))
    {
        println!("{entry} is already on the user PATH.");
        if !dry_run {
            set_process_path(bin_dir, ';');
        }
        return Ok(());
    }
    if dry_run {
        println!("DRY-RUN: would add {entry} to the user PATH.");
        return Ok(());
    }
    let updated = append_path(current.trim_end_matches(';'), &entry, ';');
    // REG_EXPAND_SZ, so %USERPROFILE% is expanded; this also updates this process's PATH
    // and tells running programs that the environment changed.
    windows_env::set_expand_string("PATH", &updated)
        .map_err(|error| format!("could not update the user PATH: {error}"))?;
    set_process_path(bin_dir, ';');
    println!("Added {entry} to the user PATH.");
    Ok(())
}

#[cfg(windows)]
fn unregister_windows_path(bin_dir: &Path, dry_run: bool) -> Result<(), String> {
    let entry = windows_path_entry(bin_dir);
    let current = user_path()?;
    let kept: Vec<&str> = current
        .split(';')
        .filter(|existing| !existing.is_empty() && !names_bin_dir(existing, bin_dir))
        .collect();
    if kept.len()
        == current
            .split(';')
            .filter(|existing| !existing.is_empty())
            .count()
    {
        println!("{entry} is not on the user PATH.");
        return Ok(());
    }
    if dry_run {
        println!("DRY-RUN: would remove {entry} from the user PATH.");
        return Ok(());
    }
    windows_env::set_expand_string("PATH", kept.join(";"))
        .map_err(|error| format!("could not update the user PATH: {error}"))?;
    println!("Removed {entry} from the user PATH.");
    Ok(())
}

// ------------------------------------------------------------------ Unix: shell profile

#[cfg_attr(not(unix), allow(dead_code))]
const PROFILE_MARKER: &str = "# Added by pandora init";

#[cfg(unix)]
fn unix_profile() -> Result<PathBuf, String> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set; cannot locate the shell profile".to_string())?;
    // zsh (the macOS default shell) reads ~/.zprofile for login shells.
    let name = if cfg!(target_os = "macos") {
        ".zprofile"
    } else {
        ".profile"
    };
    Ok(home.join(name))
}

/// `$HOME/.pandora/bin` when inside the home folder, otherwise the full path; escaped
/// for use inside double quotes.
#[cfg_attr(not(unix), allow(dead_code))]
fn shell_path(bin_dir: &Path) -> String {
    let (prefix, rest) = match home_relative(bin_dir) {
        Some(relative) => ("$HOME/", relative.to_string_lossy().replace('\\', "/")),
        None => ("", bin_dir.to_string_lossy().into_owned()),
    };
    let mut escaped = String::with_capacity(rest.len());
    for character in rest.chars() {
        if matches!(character, '"' | '\\' | '`' | '$') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    format!("{prefix}{escaped}")
}

/// The block `init` appends: adds the bin folder at the end of PATH while it exists.
#[cfg_attr(not(unix), allow(dead_code))]
fn profile_block(bin_dir: &Path) -> String {
    let path = shell_path(bin_dir);
    format!("{PROFILE_MARKER}\nif [ -d \"{path}\" ]; then\n  PATH=\"$PATH:{path}\"\nfi\n")
}

#[cfg(unix)]
async fn read_profile(profile: &Path) -> Result<String, String> {
    match fs::read_to_string(profile).await {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("could not read {}: {error}", profile.display())),
    }
}

#[cfg(unix)]
async fn register_unix_path(bin_dir: &Path, dry_run: bool) -> Result<(), String> {
    let profile = unix_profile()?;
    let contents = read_profile(&profile).await?;
    let block = profile_block(bin_dir);
    if contents.contains(&block) {
        println!(
            "{} is already registered in {}.",
            bin_dir.display(),
            profile.display()
        );
        if !dry_run {
            set_process_path(bin_dir, ':');
        }
        return Ok(());
    }
    if dry_run {
        println!(
            "DRY-RUN: would add {} to {}.",
            bin_dir.display(),
            profile.display()
        );
        return Ok(());
    }
    let mut contents = contents;
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push('\n');
    }
    contents.push_str(&block);
    fs::write(&profile, contents)
        .await
        .map_err(|error| format!("could not update {}: {error}", profile.display()))?;
    set_process_path(bin_dir, ':');
    println!("Added {} to {}.", bin_dir.display(), profile.display());
    Ok(())
}

#[cfg(unix)]
async fn unregister_unix_path(bin_dir: &Path, dry_run: bool) -> Result<(), String> {
    let profile = unix_profile()?;
    let contents = read_profile(&profile).await?;
    let block = profile_block(bin_dir);
    if !contents.contains(&block) {
        println!(
            "{} is not registered in {}.",
            bin_dir.display(),
            profile.display()
        );
        return Ok(());
    }
    if dry_run {
        println!(
            "DRY-RUN: would remove {} from {}.",
            bin_dir.display(),
            profile.display()
        );
        return Ok(());
    }
    fs::write(&profile, contents.replace(&block, ""))
        .await
        .map_err(|error| format!("could not update {}: {error}", profile.display()))?;
    println!("Removed {} from {}.", bin_dir.display(), profile.display());
    Ok(())
}

/// Reverses `init`'s PATH registration.
pub async fn unregister_bin_path(bin_dir: &Path, dry_run: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        unregister_windows_path(bin_dir, dry_run)
    }
    #[cfg(unix)]
    {
        unregister_unix_path(bin_dir, dry_run).await
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (bin_dir, dry_run);
        Err("PATH registration is not implemented for this platform".to_string())
    }
}

fn path_contains(value: &str, directory: &Path, separator: char) -> bool {
    let target = normalize_path(&directory.to_string_lossy());
    value
        .split(separator)
        .any(|entry| normalize_path(entry) == target)
}

fn normalize_path(path: &str) -> String {
    let path = path.trim().trim_matches('"').trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        path.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn append_path(existing: &str, directory: &str, separator: char) -> String {
    if existing.is_empty() {
        directory.to_string()
    } else {
        format!("{existing}{separator}{directory}")
    }
}

fn set_process_path(directory: &Path, separator: char) {
    let existing = env::var_os("PATH").unwrap_or_default();
    let existing_text = existing.to_string_lossy();
    if path_contains(&existing_text, directory, separator) {
        return;
    }
    let updated = append_path(&existing_text, &directory.to_string_lossy(), separator);
    env::set_var("PATH", updated);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from(env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap())
    }

    #[test]
    fn profile_block_appends_home_relative_bin_while_it_exists() {
        let bin = home().join(".pandora").join("bin");
        assert_eq!(
            profile_block(&bin),
            "# Added by pandora init\nif [ -d \"$HOME/.pandora/bin\" ]; then\n  PATH=\"$PATH:$HOME/.pandora/bin\"\nfi\n"
        );
        let odd = Path::new("/opt/we\"ird $dir/bin");
        if home_relative(odd).is_none() {
            assert!(profile_block(odd).contains(r#"PATH="$PATH:/opt/we\"ird \$dir/bin""#));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_entry_uses_userprofile() {
        let bin = home().join(".pandora").join("bin");
        assert_eq!(windows_path_entry(&bin), r"%USERPROFILE%\.pandora\bin");
        assert!(names_bin_dir(r"%userprofile%\.pandora\bin\", &bin));
        assert!(names_bin_dir(&bin.to_string_lossy(), &bin));
        assert!(!names_bin_dir(r"C:\other\bin", &bin));
        assert_eq!(
            windows_path_entry(Path::new(r"D:\tools\bin")),
            r"D:\tools\bin"
        );
    }
}
