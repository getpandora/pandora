//! Shared harness for the black-box command tests.
//!
//! Every test runs the real `pandora` executable inside a throwaway sandbox: all data,
//! cache, config, global, home and temp directories point into a temporary folder, proxy
//! variables are cleared, and remote resources are served locally (git repositories on
//! disk, a loopback HTTP server). Nothing touches the real user profile or the network.

#![allow(dead_code)]

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

pub struct Sandbox {
    _temp: TempDir,
    pub root: PathBuf,
}

/// Result of one `pandora` run.
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn success(&self) -> &Self {
        assert_eq!(self.code, 0, "expected success\n{self}");
        self
    }

    pub fn code(&self, code: i32) -> &Self {
        assert_eq!(self.code, code, "unexpected exit code\n{self}");
        self
    }

    pub fn stdout_has(&self, text: &str) -> &Self {
        assert!(self.stdout.contains(text), "stdout lacks {text:?}\n{self}");
        self
    }

    pub fn stderr_has(&self, text: &str) -> &Self {
        assert!(self.stderr.contains(text), "stderr lacks {text:?}\n{self}");
        self
    }

    pub fn stdout_lacks(&self, text: &str) -> &Self {
        assert!(!self.stdout.contains(text), "stdout has {text:?}\n{self}");
        self
    }
}

impl std::fmt::Display for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exit code: {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

impl From<Output> for Run {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl Sandbox {
    pub fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("pandora-test-")
            .tempdir()
            .expect("create sandbox");
        // Canonical root so paths printed by the binary compare equal to ours.
        let root = dunce(fs::canonicalize(temp.path()).expect("canonical sandbox"));
        for dir in ["data", "cache", "global", "home", "tmp", "remote"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self { _temp: temp, root }
    }

    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn global(&self) -> PathBuf {
        self.root.join("global")
    }
    pub fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }
    pub fn apps(&self) -> PathBuf {
        self.data().join("apps")
    }
    pub fn repos(&self) -> PathBuf {
        self.data().join("repos")
    }

    pub fn command(&self) -> Command {
        self.command_for(Path::new(env!("CARGO_BIN_EXE_pandora")))
    }

    /// `program` (for example an alias in the sandbox's `bin`) with the sandbox settings.
    pub fn command_for(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.root)
            .env("PANDORA", self.data())
            .env("PANDORA_CACHE", self.cache())
            .env("PANDORA_CONFIG", self.config_file())
            .env("PANDORA_GLOBAL", self.global())
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("home").join(".config"))
            .env("XDG_DATA_HOME", self.root.join("home").join(".local"))
            .env("TEMP", self.tmp())
            .env("TMP", self.tmp())
            .env("TMPDIR", self.tmp())
            .env("NO_COLOR", "1")
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .stdin(Stdio::null());
        for variable in [
            "PANDORA_LOG",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "GIT_DIR",
        ] {
            command.env_remove(variable);
        }
        command
    }

    pub fn run(&self, args: &[&str]) -> Run {
        self.command()
            .args(args)
            .output()
            .expect("run pandora")
            .into()
    }

    pub fn write_config(&self, config: Value) {
        fs::write(
            self.config_file(),
            serde_json::to_vec_pretty(&config).unwrap(),
        )
        .unwrap();
    }

    pub fn read_config(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.config_file()).unwrap()).unwrap()
    }

    /// Writes `repos/<repo>/manifests/<app>.json` (a plain directory, not a git clone).
    pub fn add_manifest(&self, repo: &str, app: &str, manifest: Value) -> PathBuf {
        let path = self
            .repos()
            .join(repo)
            .join("manifests")
            .join(format!("{app}.json"));
        write(&path, &serde_json::to_string_pretty(&manifest).unwrap());
        path
    }

    /// Creates `apps/<app>/<version>` with `current` linked to it, plus optional
    /// `install.json` (repo) and `manifest.json` as an installed app would have.
    pub fn install_fake_app(
        &self,
        app: &str,
        version: &str,
        repo: Option<&str>,
        manifest: Option<Value>,
    ) -> PathBuf {
        self.install_fake_app_in(&self.apps(), app, version, repo, manifest)
    }

    pub fn install_fake_app_in(
        &self,
        apps_dir: &Path,
        app: &str,
        version: &str,
        repo: Option<&str>,
        manifest: Option<Value>,
    ) -> PathBuf {
        let version_dir = apps_dir.join(app).join(version);
        fs::create_dir_all(&version_dir).unwrap();
        write(&version_dir.join("app.txt"), "payload");
        if let Some(repo) = repo {
            write(
                &version_dir.join("install.json"),
                &serde_json::json!({ "repo": repo }).to_string(),
            );
        }
        if let Some(manifest) = manifest {
            write(&version_dir.join("manifest.json"), &manifest.to_string());
        }
        set_current(&apps_dir.join(app), version);
        version_dir
    }

    /// Every file under the sandbox (except the temp folder) with a content hash, to prove
    /// that a dry run changed nothing.
    pub fn snapshot(&self) -> BTreeMap<PathBuf, String> {
        let mut files = BTreeMap::new();
        snapshot_into(&self.root, &self.root, &self.tmp(), &mut files);
        files
    }
}

/// Points `<app_dir>/current` at `<app_dir>/<version>` (junction on Windows, symlink on Unix).
pub fn set_current(app_dir: &Path, version: &str) {
    let link = app_dir.join("current");
    if fs::symlink_metadata(&link).is_ok() {
        #[cfg(windows)]
        junction::delete(&link).ok();
        fs::remove_dir(&link)
            .or_else(|_| fs::remove_file(&link))
            .ok();
    }
    #[cfg(windows)]
    junction::create(app_dir.join(version), &link).expect("create junction");
    #[cfg(unix)]
    std::os::unix::fs::symlink(app_dir.join(version), &link).expect("create symlink");
}

pub fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn sha512_hex(bytes: &[u8]) -> String {
    sha2::Sha512::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Files in a directory (names only), empty when it does not exist.
pub fn file_names(dir: &Path) -> Vec<String> {
    let mut names = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn snapshot_into(root: &Path, dir: &Path, skip: &Path, files: &mut BTreeMap<PathBuf, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path == skip {
            continue;
        }
        let relative = path.strip_prefix(root).unwrap().to_path_buf();
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() && !metadata.file_type().is_symlink() && !is_junction(&path) {
            files.insert(relative, "<dir>".to_string());
            snapshot_into(root, &path, skip, files);
        } else if metadata.is_file() {
            files.insert(relative, sha256_hex(&fs::read(&path).unwrap()));
        } else {
            let target = fs::read_link(&path)
                .map(|target| target.display().to_string())
                .unwrap_or_else(|_| "<link>".to_string());
            files.insert(relative, format!("link -> {target}"));
        }
    }
}

fn is_junction(path: &Path) -> bool {
    #[cfg(windows)]
    {
        junction::exists(path).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Strips the `\\?\` prefix `canonicalize` adds on Windows.
pub fn dunce(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(stripped) if !stripped.starts_with("UNC") => PathBuf::from(stripped),
        _ => path,
    }
}

// ---------------------------------------------------------------- local git remotes

/// A local git repository used as a repository remote.
pub struct GitRemote {
    pub path: PathBuf,
    repo: git2::Repository,
}

impl GitRemote {
    pub fn new(path: PathBuf) -> Self {
        let repo = git2::Repository::init(&path).expect("init remote repository");
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Pandora Tests").unwrap();
        config
            .set_str("user.email", "tests@pandora.invalid")
            .unwrap();
        Self { path, repo }
    }

    /// Writes a file and commits it on the current branch.
    pub fn commit_file(&self, relative: &str, contents: &str, message: &str) {
        write(&self.path.join(relative), contents);
        let mut index = self.repo.index().unwrap();
        index.add_path(Path::new(relative)).unwrap();
        index.write().unwrap();
        let tree = self.repo.find_tree(index.write_tree().unwrap()).unwrap();
        let signature = self.repo.signature().unwrap();
        let parent = self
            .repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok());
        let parents = parent.iter().collect::<Vec<_>>();
        self.repo
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                message,
                &tree,
                &parents,
            )
            .unwrap();
    }

    pub fn url(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

// ---------------------------------------------------------------- loopback HTTP server

/// Minimal HTTP/1.1 server on 127.0.0.1 that serves fixed bodies by path and records
/// every requested path with its headers. It lives until the test process exits.
/// Each request's path with its header lines.
type SeenHeaders = Arc<Mutex<Vec<(String, Vec<String>)>>>;

pub struct HttpServer {
    pub port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    headers: SeenHeaders,
}

impl HttpServer {
    pub fn start(routes: Vec<(&str, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
        let port = listener.local_addr().unwrap().port();
        let routes: BTreeMap<String, Vec<u8>> = routes
            .into_iter()
            .map(|(path, body)| (path.to_string(), body))
            .collect();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let headers: SeenHeaders = Arc::new(Mutex::new(Vec::new()));
        let seen_headers = Arc::clone(&headers);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut lines = Vec::new();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                        break;
                    }
                    lines.push(header.trim_end().to_string());
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                seen.lock().unwrap().push(path.clone());
                seen_headers.lock().unwrap().push((path.clone(), lines));
                let response = match routes.get(&path) {
                    Some(body) => {
                        let mut response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        response.extend_from_slice(body);
                        response
                    }
                    None => {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    }
                };
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        Self {
            port,
            requests,
            headers,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The header lines (`Name: value`, names lowercased) of the last request for `path`.
    pub fn headers_of(&self, path: &str) -> Vec<String> {
        self.headers
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(requested, _)| requested == path)
            .map(|(_, lines)| {
                lines
                    .iter()
                    .map(|line| match line.split_once(':') {
                        Some((name, value)) => {
                            format!("{}: {}", name.to_ascii_lowercase(), value.trim())
                        }
                        None => line.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Names that try to escape their directory or inject shell syntax. Every command that
/// takes an app or repository name must reject all of them.
pub const HOSTILE_NAMES: &[&str] = &[
    "..",
    "../outside",
    "..\\outside",
    "main/../../outside",
    "/etc/passwd",
    "C:\\Windows",
    "app;echo pwned",
    "app&calc",
    "app|calc",
    "$(whoami)",
    "%USERPROFILE%",
    ".hidden",
    "-rf",
    "",
];

/// A new-format manifest that installs on every platform and architecture from
/// `download` (a URL template), optionally verified by the `checksum` file template.
pub fn app_manifest(version: Option<&str>, download: &str, checksum: Option<&str>) -> Value {
    let mut manifest = serde_json::json!({
        "description": "Test app",
        "url": "https://example.invalid/",
        "updates": { "type": "raw", "url": "https://example.invalid/latest" },
        "platform": { "windows": true, "linux": true, "mac": true },
        "download": download
    });
    if let Some(version) = version {
        manifest["version"] = Value::String(version.to_string());
    }
    if let Some(checksum) = checksum {
        manifest["checksum"] = Value::String(checksum.to_string());
    }
    manifest
}
