//! `pandora list`, `prefix`, `cleanup` and `uninstall`, including manifest uninstall scripts.

mod common;
use common::{file_names, set_current, Sandbox, HOSTILE_NAMES};
use serde_json::json;
use std::fs;

/// Uninstall hooks that record the script environment into files under `pandoradir`.
fn recording_manifest(fail_pre_uninstall: bool) -> serde_json::Value {
    if cfg!(windows) {
        let pre = if fail_pre_uninstall {
            "exit /b 3".to_string()
        } else {
            r#"echo %app%:%version%:%repo%:%global%>"%pandoradir%\pre_uninstall.txt""#.to_string()
        };
        json!({
            "version": "1.0",
            "scripts": {
                "pre_uninstall": pre,
                "uninstall": r#"echo uninstaller>"%pandoradir%\uninstaller.txt""#,
                "post_uninstall": [r#"echo post>"%pandoradir%\post_uninstall.txt""#]
            }
        })
    } else {
        let pre = if fail_pre_uninstall {
            "exit 3".to_string()
        } else {
            r#"echo "$app:$version:$repo:$global" > "$pandoradir/pre_uninstall.txt""#.to_string()
        };
        json!({
            "version": "1.0",
            "scripts": {
                "pre_uninstall": pre,
                "uninstall": r#"echo uninstaller > "$pandoradir/uninstaller.txt""#,
                "post_uninstall": [r#"echo post > "$pandoradir/post_uninstall.txt""#]
            }
        })
    }
}

#[test]
fn list_shows_installed_apps_but_not_pandora_itself() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["list"])
        .success()
        .stdout_has("No installed apps found.");

    sandbox.install_fake_app("git", "2.45.0", Some("main"), None);
    sandbox.install_fake_app("7zip", "24.08", None, None);
    sandbox.install_fake_app("pandora", "0.1.0", None, None);
    // A directory without `current` is not an installed app.
    fs::create_dir_all(sandbox.apps().join("broken").join("1.0")).unwrap();

    let run = sandbox.run(&["list"]);
    run.success()
        .stdout_has("git")
        .stdout_has("2.45.0")
        .stdout_has("7zip")
        .stdout_lacks("pandora")
        .stdout_lacks("broken");
    sandbox
        .run(&["ls", "^g"])
        .success()
        .stdout_has("git")
        .stdout_lacks("7zip");
    sandbox
        .run(&["list", "(bad"])
        .code(2)
        .stderr_has("invalid query pattern");
}

#[test]
fn list_and_prefix_support_global_apps() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app_in(&sandbox.global().join("apps"), "tool", "3.0", None, None);
    sandbox.run(&["list"]).success().stdout_lacks("tool");
    sandbox
        .run(&["list", "--global"])
        .success()
        .stdout_has("tool");
    sandbox
        .run(&["prefix", "tool", "-g"])
        .success()
        .stdout_has("3.0");
    sandbox.run(&["prefix", "tool"]).code(1);
}

#[test]
fn prefix_prints_the_current_version_directory() {
    let sandbox = Sandbox::new();
    let version_dir = sandbox.install_fake_app("git", "2.45.0", None, None);
    let run = sandbox.run(&["prefix", "git"]);
    run.success();
    assert_eq!(
        std::path::PathBuf::from(run.stdout.trim()),
        version_dir,
        "prefix must resolve `current`"
    );
    sandbox
        .run(&["prefix", "missing"])
        .code(1)
        .stderr_has("has no current installation");
}

#[test]
fn prefix_rejects_hostile_names() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app("git", "1.0", None, None);
    for name in HOSTILE_NAMES {
        let run = sandbox.run(&["prefix", name]);
        assert_ne!(run.code, 0, "prefix {name:?} succeeded\n{run}");
    }
}

#[test]
fn cleanup_removes_only_old_versions() {
    let sandbox = Sandbox::new();
    let app_dir = sandbox.apps().join("git");
    sandbox.install_fake_app("git", "1.0", None, None);
    sandbox.install_fake_app("git", "2.0", None, None);
    sandbox.install_fake_app("git", "3.0", None, None);
    set_current(&app_dir, "2.0");
    sandbox.install_fake_app("pandora", "0.0.1", None, None);
    sandbox.install_fake_app("pandora", "0.0.2", None, None);

    let before = sandbox.snapshot();
    let run = sandbox.run(&["cleanup", "git", "--dry-run"]);
    run.success()
        .stdout_has("DRY-RUN: would remove git 1.0")
        .stdout_has("DRY-RUN: would remove git 3.0")
        .stdout_lacks("git 2.0");
    assert_eq!(sandbox.snapshot(), before);

    sandbox.run(&["cleanup", "git"]).success();
    assert_eq!(file_names(&app_dir), ["2.0", "current"]);
    assert!(app_dir.join("current").join("app.txt").is_file());

    // `*` (and no arguments) never touches Pandora's own versions.
    sandbox.run(&["cleanup", "*"]).success();
    sandbox.run(&["cleanup"]).success();
    assert_eq!(
        file_names(&sandbox.apps().join("pandora")),
        ["0.0.1", "0.0.2", "current"]
    );
}

#[test]
fn cleanup_and_uninstall_reject_missing_and_hostile_apps() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["cleanup", "missing"])
        .code(1)
        .stderr_has("is not installed");
    sandbox
        .run(&["uninstall", "missing"])
        .code(1)
        .stderr_has("is not installed");
    sandbox
        .run(&["uninstall"])
        .code(2)
        .stderr_has("specify an app name");

    let victim = sandbox.data().join("outside");
    fs::create_dir_all(victim.join("1.0")).unwrap();
    fs::write(victim.join("1.0").join("keep.txt"), "keep").unwrap();
    for name in HOSTILE_NAMES {
        for command in ["cleanup", "uninstall"] {
            let run = sandbox.run(&[command, name]);
            assert_ne!(run.code, 0, "{command} {name:?} succeeded\n{run}");
        }
    }
    assert!(
        victim.join("1.0").join("keep.txt").is_file(),
        "traversal removed files"
    );
}

#[test]
fn uninstall_refuses_pandora_itself() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app("pandora", "0.1.0", None, None);
    for name in ["pandora", "Pandora", "PANDORA"] {
        sandbox
            .run(&["uninstall", name])
            .code(2)
            .stderr_has("pandora self uninstall");
    }
    // `*` skips Pandora as well.
    sandbox.run(&["uninstall", "*"]).success();
    assert!(sandbox.apps().join("pandora").join("current").exists());
}

#[test]
fn uninstall_runs_scripts_and_removes_the_app() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app("tool", "1.0", Some("main"), Some(recording_manifest(false)));
    sandbox.install_fake_app("other", "1.0", None, None);

    let before = sandbox.snapshot();
    sandbox
        .run(&["uninstall", "tool", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would run pre_uninstall")
        .stdout_has("DRY-RUN: would run uninstall ")
        .stdout_has("DRY-RUN: would run post_uninstall")
        .stdout_has("DRY-RUN: would uninstall tool");
    assert_eq!(sandbox.snapshot(), before, "dry run changed files");

    sandbox
        .run(&["uninstall", "tool"])
        .success()
        .stdout_has("Uninstalled tool.");
    assert!(!sandbox.apps().join("tool").exists());
    assert!(sandbox.apps().join("other").join("current").exists());

    // Scripts saw the documented environment, with values from install.json.
    let pre = fs::read_to_string(sandbox.data().join("pre_uninstall.txt")).unwrap();
    assert_eq!(pre.trim(), "tool:1.0:main:false");
    assert!(sandbox.data().join("uninstaller.txt").is_file());
    assert!(sandbox.data().join("post_uninstall.txt").is_file());
    // Temporary script files are cleaned up.
    assert!(
        file_names(&sandbox.tmp())
            .iter()
            .all(|name| !name.starts_with("pandora-")),
        "script files left in temp: {:?}",
        file_names(&sandbox.tmp())
    );
}

#[test]
fn failing_pre_uninstall_script_keeps_the_app() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app("tool", "1.0", None, Some(recording_manifest(true)));
    sandbox
        .run(&["uninstall", "tool"])
        .code(1)
        .stderr_has("pre_uninstall script failed with exit code 3");
    assert!(sandbox
        .apps()
        .join("tool")
        .join("current")
        .join("app.txt")
        .is_file());
    assert!(!sandbox.data().join("post_uninstall.txt").exists());
}

#[test]
fn hostile_install_metadata_never_reaches_scripts() {
    let sandbox = Sandbox::new();
    let marker = sandbox.data().join("pwned.txt");
    let injected = if cfg!(windows) {
        format!("main&echo pwned>\"{}\"", marker.display())
    } else {
        format!("main;echo pwned > '{}'", marker.display())
    };
    let version_dir =
        sandbox.install_fake_app("tool", "1.0", None, Some(recording_manifest(false)));
    fs::write(
        version_dir.join("install.json"),
        json!({ "repo": injected }).to_string(),
    )
    .unwrap();

    sandbox.run(&["uninstall", "tool"]).success();
    assert!(!marker.exists(), "install.json content was executed");
    let pre = fs::read_to_string(sandbox.data().join("pre_uninstall.txt")).unwrap();
    assert_eq!(
        pre.trim(),
        "tool:1.0::false",
        "invalid repository must be dropped"
    );
}

#[test]
fn corrupt_installed_manifest_blocks_uninstall() {
    let sandbox = Sandbox::new();
    let version_dir = sandbox.install_fake_app("tool", "1.0", None, None);
    fs::write(version_dir.join("manifest.json"), "{ broken").unwrap();
    sandbox
        .run(&["uninstall", "tool"])
        .code(1)
        .stderr_has("uninstall scripts cannot be read");
    assert!(version_dir.join("app.txt").is_file());
}

/// Links inside an app directory (`current`, persisted data, a planted link) must be
/// removed as links: their targets outside the app directory survive.
#[test]
fn removal_never_follows_links_out_of_the_app_directory() {
    let sandbox = Sandbox::new();
    let outside = sandbox.data().join("persist").join("tool");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("settings.ini"), "keep").unwrap();

    sandbox.install_fake_app("tool", "1.0", None, None);
    sandbox.install_fake_app("tool", "2.0", None, None);
    let app_dir = sandbox.apps().join("tool");
    // A stale version entry that is really a link to the persisted data.
    #[cfg(windows)]
    junction::create(&outside, app_dir.join("0.9")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, app_dir.join("0.9")).unwrap();

    sandbox.run(&["cleanup", "tool"]).success();
    assert!(
        outside.join("settings.ini").is_file(),
        "cleanup followed a link"
    );

    sandbox.run(&["uninstall", "tool"]).success();
    assert!(!app_dir.exists());
    assert!(
        outside.join("settings.ini").is_file(),
        "uninstall followed a link"
    );
}
