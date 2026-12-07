//! `pandora download`: fetch, cache and verify manifest artifacts.

use crate::cli::commands::AppSelectionArgs;
use crate::system::runtime::RuntimeLayout;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use sha2::{Digest, Sha256, Sha512};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::install::*;
use super::selection::*;
use crate::repos::manifest::{host_target, valid_version, Manifest};

pub async fn download(layout: &RuntimeLayout, args: &AppSelectionArgs, dry_run: bool) -> i32 {
    if args.apps.is_empty() {
        eprintln!("Usage: pandora download <app> [app ...]");
        return 2;
    }

    if args.apps.iter().any(|app| app == "*") && args.apps.len() != 1 {
        eprintln!("pandora download: use '*' by itself to select every package.");
        return 2;
    }

    if let Some(app) = args
        .apps
        .iter()
        .find(|app| app.as_str() != "*" && !valid_app_spec(app))
    {
        eprintln!("pandora download: invalid app name '{app}'.");
        return 2;
    }

    let specifications = if args.apps.iter().any(|app| app == "*") {
        match crate::repos::manifests::available_manifest_specs(layout).await {
            Ok(specifications) => specifications,
            Err(error) => {
                eprintln!("pandora download: {error}");
                return 1;
            }
        }
    } else {
        args.apps.clone()
    };
    if specifications.is_empty() {
        println!("No repository manifests are available to download.");
        return 0;
    }

    if dry_run {
        return preview_downloads(layout, &specifications).await;
    }

    let progress = MultiProgress::new();
    let mut failed = false;
    for specification in specifications {
        match download_manifest(layout, &specification, Some(progress.clone())).await {
            Ok(_) => {}
            Err(error) => {
                eprintln!("pandora download: {error}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

pub(super) async fn preview_downloads(layout: &RuntimeLayout, specifications: &[String]) -> i32 {
    let mut failed = false;
    for specification in specifications {
        match inspect_download_plan(layout, specification).await {
            Ok((version, artifact_count)) => println!(
                "DRY-RUN: would download {artifact_count} artifact(s) for {} {version}.",
                app_label(specification)
            ),
            Err(error) => {
                eprintln!("pandora download: {error}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

/// The manifest, its version and this machine's download (URL, checksum URL), checked
/// without any request.
pub(super) async fn resolve_download(
    layout: &RuntimeLayout,
    specification: &str,
) -> Result<(Manifest, String, String, Option<String>), String> {
    if !valid_manifest_specification(specification) {
        return Err(format!("invalid app or repository name '{specification}'"));
    }
    let value = crate::repos::manifests::load_manifest(layout, specification).await?;
    let manifest = Manifest::parse(&value).map_err(|error| format!("{specification}: {error}"))?;
    let version = manifest.version.clone().ok_or_else(|| {
        format!("manifest '{specification}' has no version yet ('pandora repo update' sets it)")
    })?;
    if !valid_version(&version) {
        return Err(format!(
            "manifest '{specification}' has an unsupported version '{version}'"
        ));
    }
    let (platform, arch) = host_target();
    let (url, checksum) = manifest
        .artifact(platform, arch, &version)
        .map_err(|error| format!("{}: {error}", app_label(specification)))?;
    if let Some(download) = &manifest.download {
        download
            .request_headers()
            .map_err(|error| format!("{}: {error}", app_label(specification)))?;
    }
    for url in std::iter::once(&url).chain(checksum.iter()) {
        let parsed_url =
            reqwest::Url::parse(url).map_err(|error| format!("invalid URL '{url}': {error}"))?;
        if !matches!(parsed_url.scheme(), "http" | "https") {
            return Err(format!("unsupported download URL scheme in '{url}'"));
        }
    }
    Ok((manifest, version, url, checksum))
}

pub(super) async fn inspect_download_plan(
    layout: &RuntimeLayout,
    specification: &str,
) -> Result<(String, usize), String> {
    let (_, version, _, _) = resolve_download(layout, specification).await?;
    Ok((version, 1))
}

pub(super) async fn download_manifest(
    layout: &RuntimeLayout,
    specification: &str,
    progress: Option<MultiProgress>,
) -> Result<Vec<PathBuf>, String> {
    let (manifest, version, url, checksum) = resolve_download(layout, specification).await?;
    let app_name = app_label(specification);
    let headers = match &manifest.download {
        Some(download) => download.request_headers()?,
        None => reqwest::header::HeaderMap::new(),
    };
    let client = download_client(headers)?;
    let expected_hash = match &checksum {
        Some(checksum_url) => Some(fetch_checksum(&client, checksum_url, &url).await?),
        None => {
            eprintln!("pandora download: manifest '{specification}' has no checksum; download will be unverified.");
            None
        }
    };
    let cache_name = format!("{app_name}#{version}#{}", sanitize_url_for_cache(&url));
    let cached = layout.cache_dir.join(cache_name);
    download_to_cache(
        &client,
        &url,
        &cached,
        expected_hash.as_ref(),
        app_name,
        progress.as_ref(),
    )
    .await?;
    Ok(vec![cached])
}

/// Reads a checksum file: the line naming the download's file (or the first line) must
/// start with a sha256 or sha512 hex digest, optionally prefixed with `sha256:`.
async fn fetch_checksum(
    client: &reqwest::Client,
    checksum_url: &str,
    download_url: &str,
) -> Result<ExpectedHash, String> {
    let body = client
        .get(checksum_url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("could not fetch checksum '{checksum_url}': {error}"))?
        .text()
        .await
        .map_err(|error| format!("could not read checksum '{checksum_url}': {error}"))?;
    let file_name = download_url.rsplit('/').next().unwrap_or_default();
    let line = body
        .lines()
        .find(|line| !file_name.is_empty() && line.contains(file_name))
        .or_else(|| body.lines().find(|line| !line.trim().is_empty()))
        .unwrap_or_default();
    let token = line.split_whitespace().next().unwrap_or_default();
    parse_hash(token).map_err(|error| format!("checksum '{checksum_url}': {error}"))
}

pub(super) fn parse_hash(value: &str) -> Result<ExpectedHash, String> {
    let (algorithm, digest) = match value.split_once(':') {
        Some((algorithm, digest)) => (algorithm.to_ascii_lowercase(), digest.to_ascii_lowercase()),
        None => {
            let algorithm = if value.len() == 128 {
                "sha512"
            } else {
                "sha256"
            };
            (algorithm.to_string(), value.to_ascii_lowercase())
        }
    };
    let algorithm = match algorithm.as_str() {
        "sha256" => HashAlgorithm::Sha256,
        "sha512" => HashAlgorithm::Sha512,
        unsupported => {
            return Err(format!(
                "hash algorithm '{unsupported}' is not supported (use sha256 or sha512)"
            ));
        }
    };
    let expected_length = match algorithm {
        HashAlgorithm::Sha256 => 64,
        HashAlgorithm::Sha512 => 128,
    };
    if digest.len() != expected_length || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("no valid sha256 or sha512 digest".to_string());
    }
    Ok(ExpectedHash { algorithm, digest })
}

#[derive(Clone, Copy)]
pub(super) enum HashAlgorithm {
    Sha256,
    Sha512,
}

pub(super) struct ExpectedHash {
    algorithm: HashAlgorithm,
    digest: String,
}

pub(super) enum HashCalculator {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl HashCalculator {
    fn new(algorithm: HashAlgorithm) -> Self {
        match algorithm {
            HashAlgorithm::Sha256 => Self::Sha256(Sha256::new()),
            HashAlgorithm::Sha512 => Self::Sha512(Sha512::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(hash) => hash.update(bytes),
            Self::Sha512(hash) => hash.update(bytes),
        }
    }

    fn finish(self) -> String {
        match self {
            Self::Sha256(hash) => hex_digest(hash.finalize().as_ref()),
            Self::Sha512(hash) => hex_digest(hash.finalize().as_ref()),
        }
    }
}

pub(super) fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;

    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

/// The client for one app's download and checksum requests, carrying the manifest's
/// `download.headers` and `download.cookies`.
fn download_client(headers: reqwest::header::HeaderMap) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("pandora/", env!("CARGO_PKG_VERSION")))
        .default_headers(headers)
        .build()
        .map_err(|error| format!("could not create an HTTP client: {error}"))
}

pub(super) async fn download_to_cache(
    client: &reqwest::Client,
    url: &str,
    cache_path: &Path,
    expected_hash: Option<&ExpectedHash>,
    app_name: &str,
    progress_target: Option<&MultiProgress>,
) -> Result<(), String> {
    if let Some(expected) = expected_hash {
        if fs::try_exists(cache_path).await.unwrap_or(false) {
            let actual = hash_file(cache_path, expected.algorithm).await?;
            if actual == expected.digest {
                print_cached_download(app_name, cache_path, progress_target).await?;
                return Ok(());
            }
            fs::remove_file(cache_path)
                .await
                .map_err(|error| format!("could not remove invalid cache entry: {error}"))?;
        }
    } else if fs::try_exists(cache_path).await.unwrap_or(false) {
        print_cached_download(app_name, cache_path, progress_target).await?;
        return Ok(());
    }

    fs::create_dir_all(
        cache_path
            .parent()
            .ok_or_else(|| "invalid cache file path".to_string())?,
    )
    .await
    .map_err(|error| format!("could not create cache directory: {error}"))?;

    let filename = cache_path
        .file_name()
        .ok_or_else(|| "invalid cache file name".to_string())?;
    let mut temporary_name = filename.to_os_string();
    temporary_name.push(".download");
    let temporary_path = cache_path.with_file_name(temporary_name);
    let _temporary_file = RemoveTempOnDrop(temporary_path.clone());
    let download_result = download_to_file(
        client,
        url,
        &temporary_path,
        expected_hash,
        app_name,
        progress_target,
    )
    .await;
    download_result?;
    fs::rename(&temporary_path, cache_path)
        .await
        .map_err(|error| format!("could not move completed download into cache: {error}"))?;
    Ok(())
}

pub(super) struct RemoveTempOnDrop(PathBuf);

impl Drop for RemoveTempOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(super) async fn print_cached_download(
    app_name: &str,
    cache_path: &Path,
    progress: Option<&MultiProgress>,
) -> Result<(), String> {
    let bytes = fs::metadata(cache_path)
        .await
        .map_err(|error| {
            format!(
                "could not inspect cached file {}: {error}",
                cache_path.display()
            )
        })?
        .len();
    let message = format!("📥 {app_name} 100% {bytes}/{bytes} (0s) — cached");
    if let Some(progress) = progress {
        queue_line(progress, message);
    } else {
        println!("{message}");
    }
    Ok(())
}

pub(super) async fn download_to_file(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    expected_hash: Option<&ExpectedHash>,
    app_name: &str,
    progress_target: Option<&MultiProgress>,
) -> Result<(), String> {
    let parsed_url =
        reqwest::Url::parse(url).map_err(|error| format!("invalid URL '{url}': {error}"))?;
    if !matches!(parsed_url.scheme(), "http" | "https") {
        return Err(format!("unsupported download URL scheme in '{url}'"));
    }
    let mut response = client
        .get(parsed_url)
        .send()
        .await
        .map_err(|error| format!("request failed for '{url}': {error}"))?
        .error_for_status()
        .map_err(|error| format!("server rejected '{url}': {error}"))?;
    let content_length = response.content_length();
    let progress = match content_length {
        Some(length) => ProgressBar::new(length),
        None => {
            let progress = ProgressBar::no_length();
            progress.enable_steady_tick(Duration::from_millis(100));
            progress
        }
    };
    let progress = progress_target.map_or(progress.clone(), |target| target.add(progress));
    let template = if content_length.is_some() {
        "{spinner:.cyan} 📥 {msg} {percent}% {bytes}/{total_bytes} ({eta})"
    } else {
        "{spinner:.cyan} 📥 {msg} {bytes}/? ({eta})"
    };
    progress.set_style(
        ProgressStyle::with_template(template)
            .expect("valid download progress template")
            .progress_chars("=>-"),
    );
    progress.set_message(app_name.to_string());
    let mut file = fs::File::create(path)
        .await
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    let mut hasher = expected_hash.map(|expected| HashCalculator::new(expected.algorithm));

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("download failed for '{url}': {error}"))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        progress.inc(chunk.len() as u64);
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(&chunk);
        }
    }
    file.flush()
        .await
        .map_err(|error| format!("could not flush {}: {error}", path.display()))?;
    file.sync_all()
        .await
        .map_err(|error| format!("could not sync {}: {error}", path.display()))?;
    drop(file);

    if let (Some(expected), Some(hasher)) = (expected_hash, hasher) {
        let actual = hasher.finish();
        if actual != expected.digest {
            return Err(format!(
                "hash mismatch for '{url}': expected {}, got {actual}",
                expected.digest
            ));
        }
    }
    if progress.is_hidden() {
        println!("📥 {app_name} downloaded {} bytes", progress.position());
    }
    progress.finish_with_message(format!("📥 {app_name} downloaded"));
    Ok(())
}

pub(super) async fn hash_file(path: &Path, algorithm: HashAlgorithm) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .await
        .map_err(|error| format!("could not read cached file {}: {error}", path.display()))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut hasher = HashCalculator::new(algorithm);
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|error| format!("could not hash cached file {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finish())
}

pub(super) fn sanitize_url_for_cache(url: &str) -> String {
    hex_digest(Sha256::digest(url.as_bytes()).as_ref())
}
