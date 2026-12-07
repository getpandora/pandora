//! `pandora download` and `pandora cache`, served from a loopback HTTP server.

mod common;
use common::{
    app_manifest, file_names, sha256_hex, sha512_hex, HttpServer, Sandbox, HOSTILE_NAMES,
};
use serde_json::json;
use std::fs;

const PAYLOAD: &[u8] = b"pandora test payload\n";

fn cached(sandbox: &Sandbox, app: &str) -> Vec<String> {
    file_names(&sandbox.cache())
        .into_iter()
        .filter(|name| name.starts_with(&format!("{app}#")))
        .collect()
}

/// A manifest downloading `/<file>` and verified by `/<file>.sha256`.
fn verified(server: &HttpServer, version: &str, file: &str) -> serde_json::Value {
    let download = server.url(&format!("/{file}"));
    app_manifest(Some(version), &download, Some("{{ url }}.sha256"))
}

#[test]
fn downloads_and_verifies_sha256_and_sha512() {
    let server = HttpServer::start(vec![
        ("/a.zip", PAYLOAD.to_vec()),
        (
            "/a.zip.sha256",
            format!("{}  a.zip\n", sha256_hex(PAYLOAD)).into_bytes(),
        ),
        ("/b.zip", PAYLOAD.to_vec()),
        (
            "/b.zip.sha512",
            format!("other.zip 00\nsha512:{}  b.zip\n", sha512_hex(PAYLOAD)).into_bytes(),
        ),
    ]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "alpha", verified(&server, "1.0", "a.zip"));
    sandbox.add_manifest(
        "main",
        "beta",
        app_manifest(
            Some("2.0"),
            &server.url("/b.zip"),
            Some(&server.url("/b.zip.sha512")),
        ),
    );

    sandbox.run(&["download", "alpha", "main/beta"]).success();
    let alpha = cached(&sandbox, "alpha");
    assert_eq!(alpha.len(), 1);
    assert!(alpha[0].starts_with("alpha#1.0#"));
    assert_eq!(fs::read(sandbox.cache().join(&alpha[0])).unwrap(), PAYLOAD);
    assert_eq!(cached(&sandbox, "beta").len(), 1);
    assert!(
        file_names(&sandbox.cache())
            .iter()
            .all(|name| !name.ends_with(".download")),
        "temporary download files were left behind"
    );

    // A second run is served from the verified cache: only the checksum is fetched.
    let requests = server.requests().len();
    sandbox
        .run(&["download", "alpha"])
        .success()
        .stdout_has("cached");
    assert_eq!(&server.requests()[requests..], ["/a.zip.sha256"]);

    sandbox
        .run(&["cache", "show", "alpha"])
        .success()
        .stdout_has("alpha#1.0#")
        .stdout_has("Total: 1 file(s)")
        .stdout_lacks("beta");
    sandbox
        .run(&["cache"])
        .success()
        .stdout_has("Total: 2 file(s)");
}

#[test]
fn download_headers_and_cookies_go_with_the_download_and_its_checksum() {
    let server = HttpServer::start(vec![
        ("/jdk.zip", PAYLOAD.to_vec()),
        ("/jdk.zip.sha256", sha256_hex(PAYLOAD).into_bytes()),
    ]);
    let sandbox = Sandbox::new();
    let mut manifest = verified(&server, "21", "jdk.zip");
    manifest["download"] = json!({
        "url": manifest["download"],
        "headers": { "Referer": "https://vendor.example/downloads" },
        "cookies": { "license": "accept-terms", "region": "eu" }
    });
    sandbox.add_manifest("main", "jdk", manifest);

    sandbox.run(&["download", "jdk"]).success();
    for path in ["/jdk.zip", "/jdk.zip.sha256"] {
        let headers = server.headers_of(path);
        assert!(
            headers.contains(&"referer: https://vendor.example/downloads".to_string()),
            "{path}: {headers:?}"
        );
        assert!(
            headers.contains(&"cookie: license=accept-terms; region=eu".to_string()),
            "{path}: {headers:?}"
        );
    }
}

#[test]
fn unsafe_download_headers_are_refused_before_any_request() {
    let server = HttpServer::start(vec![("/a.zip", PAYLOAD.to_vec())]);
    let sandbox = Sandbox::new();
    let mut manifest = verified(&server, "1.0", "a.zip");
    manifest["download"] = json!({
        "url": manifest["download"],
        "headers": { "Host": "elsewhere.example" }
    });
    sandbox.add_manifest("main", "sneaky", manifest);
    sandbox
        .run(&["download", "sneaky"])
        .code(1)
        .stderr_has("download.headers: 'Host' cannot be set by a manifest");
    assert!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn templates_choose_the_download_for_this_version() {
    let server = HttpServer::start(vec![
        ("/tool-3_1.zip", PAYLOAD.to_vec()),
        ("/tool-3_1.zip.sha256", sha256_hex(PAYLOAD).into_bytes()),
    ]);
    let sandbox = Sandbox::new();
    let download = format!(
        "{}/tool-{{{{ version | replace('.', '_') }}}}.zip",
        server.url("")
    );
    sandbox.add_manifest(
        "main",
        "tool",
        app_manifest(Some("3.1"), &download, Some("{{ url }}.sha256")),
    );
    sandbox.run(&["download", "tool"]).success();
    assert_eq!(server.requests(), ["/tool-3_1.zip.sha256", "/tool-3_1.zip"]);
}

#[test]
fn hash_mismatch_fails_and_caches_nothing() {
    let server = HttpServer::start(vec![
        ("/a.zip", PAYLOAD.to_vec()),
        ("/a.zip.sha256", sha256_hex(b"something else").into_bytes()),
    ]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "tampered", verified(&server, "1.0", "a.zip"));
    sandbox
        .run(&["download", "tampered"])
        .code(1)
        .stderr_has("hash mismatch");
    assert!(
        file_names(&sandbox.cache()).is_empty(),
        "a file that failed verification must not stay in the cache: {:?}",
        file_names(&sandbox.cache())
    );
}

#[test]
fn corrupted_cache_entry_is_replaced() {
    let server = HttpServer::start(vec![
        ("/a.zip", PAYLOAD.to_vec()),
        ("/a.zip.sha256", sha256_hex(PAYLOAD).into_bytes()),
    ]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "alpha", verified(&server, "1.0", "a.zip"));
    sandbox.run(&["download", "alpha"]).success();
    let entry = sandbox.cache().join(&cached(&sandbox, "alpha")[0]);
    fs::write(&entry, b"poisoned").unwrap();

    sandbox.run(&["download", "alpha"]).success();
    assert_eq!(
        fs::read(&entry).unwrap(),
        PAYLOAD,
        "poisoned cache entry was trusted"
    );
}

#[test]
fn bad_checksum_files_stop_the_download() {
    let server = HttpServer::start(vec![
        ("/a.zip", PAYLOAD.to_vec()),
        ("/md5", b"md5:d41d8cd98f00b204e9800998ecf8427e".to_vec()),
        ("/short", b"abc123  a.zip".to_vec()),
        ("/nonhex", "z".repeat(64).into_bytes()),
        ("/empty", Vec::new()),
    ]);
    let sandbox = Sandbox::new();
    for (app, checksum, message) in [
        ("md5", "/md5", "not supported"),
        ("short", "/short", "no valid sha256 or sha512 digest"),
        ("nonhex", "/nonhex", "no valid sha256 or sha512 digest"),
        ("empty", "/empty", "no valid sha256 or sha512 digest"),
        ("missing", "/missing", "404"),
    ] {
        sandbox.add_manifest(
            "main",
            app,
            app_manifest(
                Some("1.0"),
                &server.url("/a.zip"),
                Some(&server.url(checksum)),
            ),
        );
        sandbox.run(&["download", app]).code(1).stderr_has(message);
    }
    assert!(
        !server.requests().iter().any(|path| path == "/a.zip"),
        "downloaded without a valid checksum: {:?}",
        server.requests()
    );
    assert!(file_names(&sandbox.cache()).is_empty());
}

#[test]
fn unsafe_manifests_are_refused_before_any_request() {
    let server = HttpServer::start(vec![("/a.zip", PAYLOAD.to_vec())]);
    let sandbox = Sandbox::new();
    let secret = sandbox.root.join("secret.txt");
    fs::write(&secret, "secret").unwrap();
    let file_url = format!("file:///{}", secret.to_string_lossy().replace('\\', "/"));
    let mut unsupported = app_manifest(Some("1.0"), &server.url("/a.zip"), None);
    unsupported["platform"] = json!({ "windows": false, "linux": false, "mac": false });
    let mut no_download = app_manifest(Some("1.0"), &server.url("/a.zip"), None);
    no_download.as_object_mut().unwrap().remove("download");
    let mut unknown_field = app_manifest(Some("1.0"), &server.url("/a.zip"), None);
    unknown_field["hash"] = json!("00");
    let cases = [
        (
            "file-scheme",
            app_manifest(Some("1.0"), &file_url, None),
            "unsupported download URL scheme",
        ),
        (
            "ftp-scheme",
            app_manifest(Some("1.0"), "ftp://127.0.0.1/a.zip", None),
            "unsupported download URL scheme",
        ),
        (
            "file-checksum",
            app_manifest(Some("1.0"), &server.url("/a.zip"), Some(&file_url)),
            "unsupported download URL scheme",
        ),
        (
            "traversal-version",
            app_manifest(Some("../../escape"), &server.url("/a.zip"), None),
            "unsupported version",
        ),
        (
            "no-version",
            app_manifest(None, &server.url("/a.zip"), None),
            "has no version yet",
        ),
        ("no-download", no_download, "no download"),
        ("unsupported", unsupported, "is not supported"),
        ("unknown-field", unknown_field, "unknown field"),
        (
            "bad-template",
            app_manifest(
                Some("1.0"),
                &format!("{}/{{{{ nope }}}}", server.url("")),
                None,
            ),
            "unknown template variable",
        ),
    ];
    for (app, manifest, _) in &cases {
        sandbox.add_manifest("main", app, manifest.clone());
    }
    for (app, _, message) in &cases {
        sandbox.run(&["download", app]).code(1).stderr_has(message);
        sandbox
            .run(&["download", app, "--dry-run"])
            .code(1)
            .stderr_has(message);
    }
    assert!(
        server.requests().is_empty(),
        "requests were made: {:?}",
        server.requests()
    );
    assert!(file_names(&sandbox.cache()).is_empty());
    assert!(!sandbox.root.join("escape").exists());
}

#[test]
fn missing_hash_downloads_with_a_warning() {
    let server = HttpServer::start(vec![("/a.zip", PAYLOAD.to_vec())]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest(
        "main",
        "nohash",
        app_manifest(Some("1.0"), &server.url("/a.zip"), None),
    );
    sandbox
        .run(&["download", "nohash"])
        .success()
        .stderr_has("download will be unverified");
    assert_eq!(cached(&sandbox, "nohash").len(), 1);
}

#[test]
fn server_errors_fail_cleanly() {
    let server = HttpServer::start(vec![]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest(
        "main",
        "gone",
        app_manifest(Some("1.0"), &server.url("/missing.zip"), None),
    );
    sandbox.run(&["download", "gone"]).code(1).stderr_has("404");
    assert!(file_names(&sandbox.cache()).is_empty());
}

#[test]
fn dry_run_downloads_nothing() {
    let server = HttpServer::start(vec![("/a.zip", PAYLOAD.to_vec())]);
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "alpha", verified(&server, "1.0", "a.zip"));
    let before = sandbox.snapshot();
    sandbox
        .run(&["download", "*", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would download 1 artifact(s) for alpha 1.0");
    assert!(server.requests().is_empty());
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn download_rejects_bad_selections_and_hostile_names() {
    let sandbox = Sandbox::new();
    sandbox.run(&["download"]).code(2).stderr_has("Usage:");
    sandbox
        .run(&["download", "*", "alpha"])
        .code(2)
        .stderr_has("use '*' by itself");
    for name in HOSTILE_NAMES {
        let run = sandbox.run(&["download", name]);
        assert_ne!(run.code, 0, "download {name:?} succeeded\n{run}");
    }
    assert!(file_names(&sandbox.cache()).is_empty());
}

#[test]
fn cache_show_handles_empty_and_hostile_input() {
    let sandbox = Sandbox::new();
    fs::remove_dir_all(sandbox.cache()).unwrap();
    sandbox
        .run(&["cache", "show"])
        .success()
        .stdout_has("The download cache is empty.");
    for name in ["../x", "a/b", "$(whoami)", ".."] {
        sandbox
            .run(&["cache", "show", name])
            .code(2)
            .stderr_has("invalid app name");
    }
}
