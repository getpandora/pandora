//! `pandora init` and `pandora self update|check|uninstall`.
//!
//! On Windows a real `init` writes the user PATH in the registry, so only its dry run is
//! exercised there; on Unix the PATH goes to a profile file inside the sandbox home.

mod common;
use common::{file_names, Sandbox};
use serde_json::json;
use std::fs;

#[test]
fn init_dry_run_plans_everything_and_changes_nothing() {
    let sandbox = Sandbox::new();
    fs::remove_dir_all(sandbox.data()).unwrap();
    let before = sandbox.snapshot();
    sandbox
        .run(&["init", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would initialize configuration")
        .stdout_has("DRY-RUN: would create directory")
        .stdout_has("DRY-RUN: would copy")
        .stdout_has("DRY-RUN: Pandora initialization plan is ready.");
    assert_eq!(sandbox.snapshot(), before);
    assert!(!sandbox.config_file().exists());
}

#[cfg(unix)]
#[test]
fn init_installs_itself_and_registers_path_in_the_sandbox_profile() {
    let sandbox = Sandbox::new();
    sandbox.add_manifest("main", "git", json!({ "version": "1" }));
    sandbox
        .run(&["init"])
        .success()
        .stdout_has("Pandora initialization is complete.");

    let config = sandbox.read_config();
    assert!(config.get("root_path").is_some() && config.get("cache_path").is_some());
    let executable = sandbox.data().join("bin").join("pandora");
    assert!(executable.exists(), "bin link missing");
    assert!(sandbox
        .apps()
        .join("pandora")
        .join("current")
        .join("pandora")
        .exists());
    // The sandbox data folder is outside HOME, so the block uses its full path.
    let profile = sandbox
        .root
        .join("home")
        .join(if cfg!(target_os = "macos") {
            ".zprofile"
        } else {
            ".profile"
        });
    let block = format!(
        "# Added by pandora init\nif [ -d \"{bin}\" ]; then\n  PATH=\"$PATH:{bin}\"\nfi\n",
        bin = sandbox.data().join("bin").display()
    );
    assert!(
        fs::read_to_string(&profile).unwrap().contains(&block),
        "missing PATH block in {}",
        profile.display()
    );

    // Running init again is idempotent.
    sandbox
        .run(&["init"])
        .success()
        .stdout_has("Configuration is already initialized.");

    sandbox
        .run(&["self", "uninstall", "--yes"])
        .success()
        .stdout_has("were kept");
    assert!(!sandbox.apps().join("pandora").exists());
    assert!(fs::symlink_metadata(&executable).is_err());
    assert!(
        !fs::read_to_string(&profile).unwrap().contains(&block),
        "self uninstall must remove the PATH block"
    );
    assert!(
        sandbox.repos().join("main").exists(),
        "repositories must be kept"
    );
}

#[test]
fn self_update_and_check_skip_without_a_repository() {
    let sandbox = Sandbox::new();
    sandbox
        .run(&["self", "update"])
        .success()
        .stdout_has("Pandora self update skipped");
    sandbox
        .run(&["self", "check"])
        .success()
        .stdout_has("Pandora self check skipped");
}

#[test]
fn self_update_and_check_reject_malformed_repositories() {
    let sandbox = Sandbox::new();
    for repository in ["just-owner", "/repo", "owner/", "owner/repo/extra"] {
        sandbox.write_config(json!({ "self-update-repository": repository }));
        for operation in ["update", "check"] {
            sandbox
                .run(&["self", operation])
                .code(1)
                .stderr_has("OWNER/REPOSITORY");
        }
    }
}

#[test]
fn self_update_and_check_dry_run_make_no_requests() {
    let sandbox = Sandbox::new();
    sandbox.write_config(json!({ "self-update-repository": "owner/repo" }));
    let before = sandbox.snapshot();
    sandbox
        .run(&["self", "update", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would update Pandora from GitHub repository 'owner/repo'");
    sandbox
        .run(&["self", "check", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would check GitHub repository 'owner/repo'");
    assert_eq!(sandbox.snapshot(), before);
}

#[test]
fn self_uninstall_removes_only_pandora() {
    let sandbox = Sandbox::new();
    sandbox.install_fake_app("pandora", "0.1.0", None, None);
    sandbox.install_fake_app("git", "1.0", None, None);
    sandbox.add_manifest("main", "git", json!({ "version": "1" }));
    fs::write(sandbox.cache().join("git#1.0#x"), "cached").unwrap();
    sandbox.write_config(json!({ "proxy": "none" }));

    let before = sandbox.snapshot();
    sandbox
        .run(&["self", "uninstall", "--dry-run"])
        .success()
        .stdout_has("DRY-RUN: would remove");
    assert_eq!(sandbox.snapshot(), before);

    // Without --yes and without an answer (stdin is empty) nothing is removed.
    sandbox
        .run(&["self", "uninstall"])
        .success()
        .stdout_has("Cancelled.");
    assert!(sandbox.apps().join("pandora").exists());

    sandbox
        .run(&["self", "uninstall", "-y"])
        .success()
        .stdout_has("were kept");
    assert!(!sandbox.apps().join("pandora").exists());
    assert!(sandbox.apps().join("git").join("current").exists());
    assert!(sandbox.repos().join("main").exists());
    assert_eq!(file_names(&sandbox.cache()), ["git#1.0#x"]);
    assert_eq!(sandbox.read_config(), json!({ "proxy": "none" }));
}
