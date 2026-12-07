//! Platform links used for `current` version directories and `bin` entries.
//!
//! Windows: directories use NTFS junctions (no administrator rights or Developer Mode
//! needed); files use symbolic links and fall back to hard links when the account may not
//! create symbolic links. Unix: symbolic links for both.

use std::io;
use std::path::{Path, PathBuf};
use tokio::fs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Directory,
    File,
}

impl LinkKind {
    fn label(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Self::Directory, true) => "junction",
            _ => "symbolic link",
        }
    }
}

/// Makes `link` point at `target`, replacing a stale link. Returns without changes when the
/// link already resolves to `target`.
pub async fn ensure_link(
    link: &Path,
    target: &Path,
    kind: LinkKind,
    dry_run: bool,
) -> Result<(), String> {
    let target = absolute_path(target)?;
    let label = kind.label();
    match fs::symlink_metadata(link).await {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let existing = fs::read_link(link)
                .await
                .map_err(|error| format!("could not read link {}: {error}", link.display()))?;
            let existing = if existing.is_absolute() {
                existing
            } else {
                link.parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(existing)
            };
            if same_path(&existing, &target).await {
                println!("Link {} is already configured.", link.display());
                return Ok(());
            }
            if dry_run {
                println!(
                    "DRY-RUN: would replace {label} {} -> {}.",
                    link.display(),
                    target.display()
                );
                return Ok(());
            }
            remove_link(link)
                .await
                .map_err(|error| format!("could not replace link {}: {error}", link.display()))?;
        }
        Ok(metadata) if kind == LinkKind::File && metadata.is_file() => {
            // A hard-link fallback from an earlier run: keep it when it already holds the
            // target's bytes, otherwise refresh it. Only Pandora-owned paths reach this.
            if files_identical(link, &target).await {
                println!("Link {} is already configured.", link.display());
                return Ok(());
            }
            if dry_run {
                println!(
                    "DRY-RUN: would replace {} with a link to {}.",
                    link.display(),
                    target.display()
                );
                return Ok(());
            }
            fs::remove_file(link)
                .await
                .map_err(|error| format!("could not replace {}: {error}", link.display()))?;
        }
        Ok(_) => {
            return Err(format!(
                "refusing to replace existing non-link path {}",
                link.display()
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if dry_run {
                println!(
                    "DRY-RUN: would create {label} {} -> {}.",
                    link.display(),
                    target.display()
                );
                return Ok(());
            }
        }
        Err(error) => {
            return Err(format!(
                "could not inspect link {}: {error}",
                link.display()
            ));
        }
    }

    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    create_link(&target, link, kind)
        .map_err(|error| format!("could not create link {}: {error}", link.display()))
}

/// Removes a link (junction, symbolic link or hard-link fallback) without touching its target.
pub async fn remove_link(link: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(link).await?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if metadata.file_type().is_symlink_dir() || metadata.is_dir() {
            return fs::remove_dir(link).await;
        }
    }
    let _ = metadata;
    fs::remove_file(link).await
}

fn create_link(target: &Path, link: &Path, kind: LinkKind) -> io::Result<()> {
    #[cfg(windows)]
    {
        match kind {
            LinkKind::Directory => junction::create(target, link),
            LinkKind::File => match std::os::windows::fs::symlink_file(target, link) {
                Ok(()) => Ok(()),
                // ERROR_PRIVILEGE_NOT_HELD: no Developer Mode and not elevated.
                Err(error)
                    if error.raw_os_error() == Some(1314)
                        || error.kind() == io::ErrorKind::PermissionDenied =>
                {
                    std::fs::hard_link(target, link)
                }
                Err(error) => Err(error),
            },
        }
    }
    #[cfg(unix)]
    {
        let _ = kind;
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (target, link, kind);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "links are not supported on this platform",
        ))
    }
}

/// Compares paths the way the filesystem does: resolved when both exist, otherwise by a
/// normalized spelling (verbatim prefix, separators, trailing separators and, on Windows, case).
pub async fn same_path(left: &Path, right: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (fs::canonicalize(left).await, fs::canonicalize(right).await) {
        return left == right;
    }
    normalize(left) == normalize(right)
}

/// Strips the Windows verbatim prefix (`\\?\`) for display and comparison.
pub fn display_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

fn normalize(path: &Path) -> String {
    let text = display_path(path).to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        text.replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        text.trim_end_matches('/').to_string()
    }
}

async fn files_identical(left: &Path, right: &Path) -> bool {
    match (fs::read(left).await, fs::read(right).await) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

pub fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .map_err(|error| format!("could not resolve {}: {error}", path.display()))
    }
}
