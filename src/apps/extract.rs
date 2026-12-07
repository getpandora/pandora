//! Unpacks a downloaded artifact into an app's version folder.
//!
//! The format is recognized from the file's first bytes, not its name: zip, 7z, tar
//! (plain, gzip, xz, bzip2 or zstd compressed) and MSI. Anything else is a single file
//! (an executable, an AppImage, a script) and is copied as is under its download name.
//!
//! Every entry is checked before it is written: absolute paths, drive prefixes and `..`
//! are refused, so an archive cannot write outside the folder. Links inside archives are
//! created last and only when they point inside the folder; on Windows they become copies.
//! When everything sits in one top folder (`jdk-21.0.2/...`), its content becomes the
//! version folder, so paths in a manifest stay the same from one version to the next.

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarXz,
    TarBz2,
    TarZst,
    Msi,
    File,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZ => "7z",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarBz2 => "tar.bz2",
            Self::TarZst => "tar.zst",
            Self::Msi => "msi",
            Self::File => "file",
        }
    }
}

/// Recognizes the artifact's format from its first bytes.
pub fn detect(path: &Path) -> io::Result<Kind> {
    let mut head = [0u8; 262];
    let mut file = File::open(path)?;
    let mut read = 0;
    while read < head.len() {
        match file.read(&mut head[read..])? {
            0 => break,
            count => read += count,
        }
    }
    let head = &head[..read];
    Ok(
        if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
            Kind::Zip
        } else if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
            Kind::SevenZ
        } else if head.starts_with(&[0x1F, 0x8B]) {
            Kind::TarGz
        } else if head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
            Kind::TarXz
        } else if head.starts_with(b"BZh") {
            Kind::TarBz2
        } else if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            Kind::TarZst
        } else if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
            Kind::Msi
        } else if head.len() >= 262 && &head[257..262] == b"ustar" {
            Kind::Tar
        } else {
            Kind::File
        },
    )
}

/// Unpacks `archive` into `dest`, which must not exist yet. `file_name` is the download's
/// file name, used when the artifact is a single file. On failure nothing is left behind.
pub fn extract(archive: &Path, file_name: &str, dest: &Path) -> Result<Kind, String> {
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    let mut kind = detect(archive)
        .map_err(|error| format!("could not read {}: {error}", archive.display()))?;
    // A Java archive is a zip, but the program is the `.jar` itself.
    if kind == Kind::Zip
        && Path::new(file_name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
    {
        kind = Kind::File;
    }
    let mut staging = dest.as_os_str().to_os_string();
    staging.push(".extract");
    let staging = PathBuf::from(staging);
    if staging.exists() {
        fs::remove_dir_all(&staging)
            .map_err(|error| format!("could not clear {}: {error}", staging.display()))?;
    }
    let result = fs::create_dir_all(&staging)
        .map_err(|error| format!("could not create {}: {error}", staging.display()))
        .and_then(|()| unpack(kind, archive, file_name, &staging))
        .and_then(|()| move_root(&staging, dest));
    let _ = fs::remove_dir_all(&staging);
    match result {
        Ok(()) => Ok(kind),
        Err(error) => {
            let _ = fs::remove_dir_all(dest);
            Err(format!(
                "could not extract {} ({}): {error}",
                file_name,
                kind.name()
            ))
        }
    }
}

fn unpack(kind: Kind, archive: &Path, file_name: &str, dest: &Path) -> Result<(), String> {
    let open = || File::open(archive).map_err(|error| error.to_string());
    match kind {
        Kind::Zip => unpack_zip(open()?, dest),
        Kind::SevenZ => unpack_7z(archive, dest),
        Kind::Tar => unpack_tar(BufReader::new(open()?), dest),
        Kind::TarGz => unpack_tar(
            flate2::read::MultiGzDecoder::new(BufReader::new(open()?)),
            dest,
        ),
        Kind::TarXz => unpack_tar(liblzma::read::XzDecoder::new(BufReader::new(open()?)), dest),
        Kind::TarBz2 => unpack_tar(
            bzip2::read::MultiBzDecoder::new(BufReader::new(open()?)),
            dest,
        ),
        Kind::TarZst => unpack_tar(
            zstd::stream::read::Decoder::new(open()?).map_err(|error| error.to_string())?,
            dest,
        ),
        #[cfg(windows)]
        Kind::Msi => unpack_msi(archive, dest),
        #[cfg(not(windows))]
        Kind::Msi => Err("MSI packages are Windows installers".to_string()),
        Kind::File => copy_single(archive, file_name, dest),
    }
}

/// When `staging` holds exactly one folder, that folder becomes `dest`; otherwise
/// `staging` itself does.
fn move_root(staging: &Path, dest: &Path) -> Result<(), String> {
    let entries: Vec<_> = fs::read_dir(staging)
        .map_err(|error| error.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())?;
    let source = match entries.as_slice() {
        [only] if only.file_type().map(|kind| kind.is_dir()).unwrap_or(false) => only.path(),
        _ => staging.to_path_buf(),
    };
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    fs::rename(&source, dest)
        .map_err(|error| format!("could not move into {}: {error}", dest.display()))
}

/// Joins an archive member name to `dest`, refusing anything that would leave it.
/// Both `/` and `\` separate components; empty and `.` components are skipped.
pub fn safe_join(dest: &Path, name: &str) -> Result<PathBuf, String> {
    if name.starts_with(['/', '\\']) {
        return Err(format!("'{name}' is an absolute path"));
    }
    let mut path = dest.to_path_buf();
    let mut depth = 0;
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return Err(format!("'{name}' leaves the app folder")),
            _ => {}
        }
        if part.contains(':')
            || part.contains('\0')
            || cfg!(windows) && (part.ends_with([' ', '.']) || reserved_on_windows(part))
        {
            return Err(format!("'{name}' is not a safe file name"));
        }
        let component = Path::new(part);
        if !matches!(component.components().next(), Some(Component::Normal(_))) {
            return Err(format!("'{name}' is not a safe file name"));
        }
        path.push(part);
        depth += 1;
    }
    if depth == 0 {
        return Err(format!("'{name}' names no file"));
    }
    Ok(path)
}

/// Device names Windows opens instead of a file, with or without an extension
/// (`NUL`, `con.txt`, `COM1.log`).
fn reserved_on_windows(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.as_bytes()[3].is_ascii_digit()
        && upper.as_bytes()[3] != b'0')
}

fn write_file(path: &Path, reader: &mut dyn Read, executable: bool) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    io::copy(reader, &mut file).map_err(|error| format!("{}: {error}", path.display()))?;
    set_executable(path, executable)
}

#[cfg(unix)]
fn set_executable(path: &Path, executable: bool) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if executable {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_path: &Path, _executable: bool) -> Result<(), String> {
    Ok(())
}

/// A link found in an archive, created after every regular file exists.
struct Link {
    path: PathBuf,
    /// Symbolic links: the target as written, relative to the link's folder.
    /// Hard links: the target's member name, relative to the archive root.
    target: String,
    hard: bool,
}

fn create_links(dest: &Path, links: Vec<Link>) -> Result<(), String> {
    // The lexical check below cannot see links created earlier in this loop (`s -> .`
    // makes `s/l -> ../x` leave the folder), so each result is also checked on disk.
    let root = fs::canonicalize(dest).map_err(|error| format!("{}: {error}", dest.display()))?;
    let outside = |path: &Path| {
        fs::canonicalize(path).is_ok_and(|real| !real.starts_with(&root))
            || path
                .parent()
                .and_then(|parent| fs::canonicalize(parent).ok())
                .is_some_and(|real| !real.starts_with(&root))
    };
    // Copies need their target on disk; a link to another link waits for a later pass.
    let mut pending = links;
    while !pending.is_empty() {
        let count = pending.len();
        let mut waiting = Vec::new();
        for link in pending {
            let base = if link.hard {
                dest.to_path_buf()
            } else {
                link.path.parent().unwrap_or(dest).to_path_buf()
            };
            if link.target.starts_with(['/', '\\']) || link.target.contains(':') {
                return Err(format!(
                    "link {} points outside the app folder",
                    link.path.display()
                ));
            }
            let target = normalize_within(dest, &base, &link.target).ok_or_else(|| {
                format!("link {} points outside the app folder", link.path.display())
            })?;
            if let Some(parent) = link.path.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            if outside(&link.path) {
                return Err(format!(
                    "link {} points outside the app folder",
                    link.path.display()
                ));
            }
            #[cfg(unix)]
            if !link.hard {
                std::os::unix::fs::symlink(&link.target, &link.path)
                    .map_err(|error| format!("{}: {error}", link.path.display()))?;
                if outside(&link.path) {
                    let _ = fs::remove_file(&link.path);
                    return Err(format!(
                        "link {} points outside the app folder",
                        link.path.display()
                    ));
                }
                continue;
            }
            // Hard links, and symbolic links on Windows, become copies of their target.
            if outside(&target) {
                return Err(format!(
                    "link {} points outside the app folder",
                    link.path.display()
                ));
            }
            if target.is_file() {
                fs::copy(&target, &link.path)
                    .map_err(|error| format!("{}: {error}", link.path.display()))?;
            } else if target.is_dir() {
                copy_dir(&target, &link.path)?;
            } else {
                waiting.push(link);
            }
        }
        if waiting.len() == count {
            let link = &waiting[0];
            return Err(format!(
                "link {} points at {}, which the archive does not contain",
                link.path.display(),
                link.target
            ));
        }
        pending = waiting;
    }
    Ok(())
}

/// Copies a folder that a link in the archive points at (links become copies on Windows).
fn copy_dir(source: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|error| format!("{}: {error}", dest.display()))?;
    for entry in fs::read_dir(source).map_err(|error| format!("{}: {error}", source.display()))? {
        let entry = entry.map_err(|error| format!("{}: {error}", source.display()))?;
        let path = entry.path();
        let to = dest.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &to)?;
        } else {
            fs::copy(&path, &to).map_err(|error| format!("{}: {error}", to.display()))?;
        }
    }
    Ok(())
}

/// Resolves `relative` against `base` without touching the disk and checks the result
/// stays inside `root`.
fn normalize_within(root: &Path, base: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = base.to_path_buf();
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if path == root || !path.pop() {
                    return None;
                }
            }
            part => path.push(part),
        }
    }
    path.starts_with(root).then_some(path)
}

// ---------------------------------------------------------------------------------------
// formats

fn unpack_zip(file: File, dest: &Path) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(BufReader::new(file)).map_err(|error| error.to_string())?;
    let mut links = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
        let name = entry
            .name()
            .map_err(|error| error.to_string())?
            .into_owned();
        let path = safe_join(dest, &name)?;
        if entry.is_dir() {
            fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        } else if entry.is_symlink() {
            let mut target = String::new();
            entry
                .read_to_string(&mut target)
                .map_err(|error| error.to_string())?;
            links.push(Link {
                path,
                target,
                hard: false,
            });
        } else {
            let executable = entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
            write_file(&path, &mut entry, executable)?;
        }
    }
    create_links(dest, links)
}

fn unpack_tar(reader: impl Read, dest: &Path) -> Result<(), String> {
    let mut archive = tar::Archive::new(reader);
    let mut links = Vec::new();
    for entry in archive.entries().map_err(|error| error.to_string())? {
        let mut entry = entry.map_err(|error| error.to_string())?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions()
            || kind.is_pax_local_extensions()
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink()
        {
            continue;
        }
        let path = safe_join(dest, &name)?;
        if kind.is_dir() {
            fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        } else if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name_bytes()
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .ok_or_else(|| format!("link '{name}' has no target"))?;
            links.push(Link {
                path,
                target,
                hard: kind.is_hard_link(),
            });
        } else if kind.is_file() || kind == tar::EntryType::Continuous {
            let executable = entry.header().mode().is_ok_and(|mode| mode & 0o111 != 0);
            write_file(&path, &mut entry, executable)?;
        }
        // Devices, fifos and other special entries are not app files.
    }
    create_links(dest, links)
}

fn unpack_7z(archive: &Path, dest: &Path) -> Result<(), String> {
    let mut reader = sevenz_rust2::ArchiveReader::open(archive, sevenz_rust2::Password::empty())
        .map_err(|error| error.to_string())?;
    let mut failure = None;
    reader
        .for_each_entries(|entry, data| {
            let result = (|| {
                let path = safe_join(dest, entry.name())?;
                if entry.is_directory() {
                    fs::create_dir_all(&path).map_err(|error| error.to_string())
                } else if entry.is_anti_item() {
                    Ok(())
                } else {
                    write_file(&path, data, false)
                }
            })();
            match result {
                Ok(()) => Ok(true),
                Err(error) => {
                    failure = Some(error);
                    Ok(false)
                }
            }
        })
        .map_err(|error| error.to_string())?;
    failure.map_or(Ok(()), Err)
}

fn copy_single(archive: &Path, file_name: &str, dest: &Path) -> Result<(), String> {
    let name = file_name.rsplit(['/', '\\']).next().unwrap_or_default();
    let path = safe_join(dest, name)?;
    let mut source = File::open(archive).map_err(|error| error.to_string())?;
    write_file(&path, &mut source, true)
}

// ---------------------------------------------------------------------------------------
// MSI: files from the File table, placed by the Directory table, read from the cabinets
// embedded in the package. Standard folders (ProgramFilesFolder and the like) are the
// root, so the result is what an administrative install puts under the product folder.

#[cfg(windows)]
fn unpack_msi(archive: &Path, dest: &Path) -> Result<(), String> {
    use std::collections::{BTreeMap, HashMap};

    let mut package = msi::open(archive).map_err(|error| error.to_string())?;
    let text = |row: &msi::Row, column: &str| row[column].as_str().map(str::to_string);
    let number = |row: &msi::Row, column: &str| row[column].as_int();

    // Directory id -> (parent id, folder name).
    let mut directories: HashMap<String, (Option<String>, String)> = HashMap::new();
    for row in package
        .select_rows(msi::Select::table("Directory"))
        .map_err(|error| format!("Directory table: {error}"))?
    {
        let id = text(&row, "Directory").unwrap_or_default();
        let parent = text(&row, "Directory_Parent").filter(|parent| parent != &id);
        let name = target_name(&text(&row, "DefaultDir").unwrap_or_default());
        directories.insert(id, (parent, name));
    }
    let mut components: HashMap<String, String> = HashMap::new();
    for row in package
        .select_rows(msi::Select::table("Component"))
        .map_err(|error| format!("Component table: {error}"))?
    {
        if let (Some(component), Some(directory)) =
            (text(&row, "Component"), text(&row, "Directory_"))
        {
            components.insert(component, directory);
        }
    }
    // Media rows sorted by LastSequence: which cabinet holds which sequence range.
    let mut media: Vec<(i32, Option<String>)> = Vec::new();
    for row in package
        .select_rows(msi::Select::table("Media"))
        .map_err(|error| format!("Media table: {error}"))?
    {
        media.push((
            number(&row, "LastSequence").unwrap_or(0),
            text(&row, "Cabinet").filter(|name| !name.is_empty()),
        ));
    }
    media.sort_by_key(|(last, _)| *last);

    // Cabinet stream -> [(member id, path)].
    let mut by_cabinet: BTreeMap<String, Vec<(String, PathBuf)>> = BTreeMap::new();
    for row in package
        .select_rows(msi::Select::table("File"))
        .map_err(|error| format!("File table: {error}"))?
    {
        let id = text(&row, "File").unwrap_or_default();
        let component = text(&row, "Component_").unwrap_or_default();
        let sequence = number(&row, "Sequence").unwrap_or(0);
        let name = long_name(&text(&row, "FileName").unwrap_or_default());
        let directory = components
            .get(&component)
            .ok_or_else(|| format!("file '{id}' has no component"))?;
        let folder = directory_path(directory, &directories, 0)?;
        let path = safe_join(dest, &format!("{folder}/{name}"))?;
        let cabinet = media
            .iter()
            .find(|(last, _)| sequence <= *last)
            .and_then(|(_, cabinet)| cabinet.clone())
            .ok_or_else(|| format!("file '{name}' is not in a cabinet inside the package"))?;
        let stream = cabinet
            .strip_prefix('#')
            .ok_or_else(|| format!("file '{name}' is in the external cabinet '{cabinet}'"))?
            .to_string();
        by_cabinet.entry(stream).or_default().push((id, path));
    }

    for (stream, files) in by_cabinet {
        let mut bytes = Vec::new();
        package
            .read_stream(&stream)
            .map_err(|error| format!("cabinet '{stream}': {error}"))?
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cabinet '{stream}': {error}"))?;
        let mut cabinet = cabinet::Cabinet::new(io::Cursor::new(bytes))
            .map_err(|error| format!("cabinet '{stream}': {error}"))?;
        for (id, path) in files {
            let mut member = cabinet
                .read_file(&id)
                .map_err(|error| format!("cabinet '{stream}' member '{id}': {error}"))?;
            write_file(&path, &mut member, false)?;
        }
    }
    Ok(())
}

/// `DefaultDir` is `target[:source]`, each `short|long`; `.` means the parent folder.
#[cfg_attr(not(windows), allow(dead_code))]
fn target_name(default_dir: &str) -> String {
    let target = default_dir.split(':').next().unwrap_or_default();
    long_name(target)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn long_name(name: &str) -> String {
    name.rsplit('|').next().unwrap_or_default().to_string()
}

/// The folder of `id` relative to the package root, standard folders removed.
#[cfg(windows)]
fn directory_path(
    id: &str,
    directories: &std::collections::HashMap<String, (Option<String>, String)>,
    depth: usize,
) -> Result<String, String> {
    if depth > 64 {
        return Err("the Directory table has a cycle".into());
    }
    let (parent, name) = directories
        .get(id)
        .ok_or_else(|| format!("unknown directory '{id}'"))?;
    let Some(parent) = parent else {
        return Ok(String::new()); // TARGETDIR
    };
    let standard = id.ends_with("Folder")
        && directories
            .get(parent)
            .is_some_and(|(above, _)| above.is_none());
    let above = directory_path(parent, directories, depth + 1)?;
    if standard || name == "." || name.is_empty() {
        return Ok(above);
    }
    Ok(if above.is_empty() {
        name.clone()
    } else {
        format!("{above}/{name}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pandora-extract-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buffer = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            for (name, data) in entries {
                writer
                    .start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        buffer.into_inner()
    }

    fn tar_gz_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            for (name, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, name, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        encoder.finish().unwrap()
    }

    #[test]
    fn zip_with_one_top_folder_is_unwrapped() {
        let dir = scratch("zip");
        let archive = dir.join("a.zip");
        fs::write(
            &archive,
            zip_bytes(&[("jdk-21/bin/java", b"java"), ("jdk-21/release", b"21")]),
        )
        .unwrap();
        let dest = dir.join("21");
        assert_eq!(extract(&archive, "a.zip", &dest).unwrap(), Kind::Zip);
        assert_eq!(fs::read(dest.join("bin").join("java")).unwrap(), b"java");
        assert!(!dir.join("21.extract").exists());
    }

    #[test]
    fn tar_gz_with_several_top_entries_is_kept_as_is() {
        let dir = scratch("tgz");
        let archive = dir.join("a.tgz");
        fs::write(
            &archive,
            tar_gz_bytes(&[("tool", b"bin"), ("README", b"doc")]),
        )
        .unwrap();
        let dest = dir.join("1.0");
        assert_eq!(extract(&archive, "a.tgz", &dest).unwrap(), Kind::TarGz);
        assert_eq!(fs::read(dest.join("tool")).unwrap(), b"bin");
        assert!(dest.join("README").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(dest.join("tool"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o111,
                0
            );
        }
    }

    #[test]
    fn single_files_keep_their_download_name() {
        let dir = scratch("file");
        let archive = dir.join("cached");
        fs::write(&archive, b"#!/bin/sh\necho hi\n").unwrap();
        let dest = dir.join("2.0");
        assert_eq!(
            extract(&archive, "tool-linux-x64", &dest).unwrap(),
            Kind::File
        );
        assert!(dest.join("tool-linux-x64").is_file());
    }

    #[test]
    fn escaping_entries_are_refused_and_nothing_is_left() {
        let dir = scratch("evil");
        let archive = dir.join("evil.zip");
        fs::write(
            &archive,
            zip_bytes(&[("ok.txt", b"ok"), ("../evil.txt", b"x")]),
        )
        .unwrap();
        let dest = dir.join("1.0");
        let error = extract(&archive, "evil.zip", &dest).unwrap_err();
        assert!(error.contains("leaves the app folder"), "{error}");
        assert!(
            !dest.exists() && !dir.join("evil.txt").exists() && !dir.join("1.0.extract").exists()
        );

        for name in ["/etc/passwd", "C:/x", "a/../../b", "..", "a\\..\\..\\b"] {
            assert!(safe_join(&dir, name).is_err(), "{name}");
        }
        #[cfg(windows)]
        for name in ["a/NUL", "con.txt", "x/Com1.log", "lpt9", "a.", "b "] {
            assert!(safe_join(&dir, name).is_err(), "{name}");
        }
        assert!(
            reserved_on_windows("aux.h")
                && !reserved_on_windows("console")
                && !reserved_on_windows("com0")
        );
        assert_eq!(
            safe_join(&dir, "./a//b\\c").unwrap(),
            dir.join("a").join("b").join("c")
        );
    }

    #[test]
    fn links_must_stay_inside() {
        let root = Path::new("/app");
        assert_eq!(
            normalize_within(root, &root.join("lib"), "libx.so.1"),
            Some(root.join("lib").join("libx.so.1"))
        );
        assert_eq!(
            normalize_within(root, &root.join("bin"), "../lib/x"),
            Some(root.join("lib").join("x"))
        );
        assert_eq!(
            normalize_within(root, &root.join("bin"), "../../etc/passwd"),
            None
        );
    }

    #[test]
    fn msi_names() {
        assert_eq!(
            target_name("PROGRA~1|Program Files:SourceDir"),
            "Program Files"
        );
        assert_eq!(target_name("."), ".");
        assert_eq!(long_name("JAVA~1.EXE|java.exe"), "java.exe");
        assert_eq!(long_name("readme.txt"), "readme.txt");
    }
}
