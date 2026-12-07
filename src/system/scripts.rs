//! Manifest script hooks from `scripts` (`pre_install`, `install`, `post_install`,
//! `pre_uninstall`, `uninstall`, `post_uninstall`).
//!
//! Scripts run only while Pandora itself runs them, with the platform's native shell:
//! `cmd.exe` on Windows (scripts use `%dir%`-style variables), `/bin/bash` on Linux and
//! `/bin/zsh` on macOS (both use `$dir`-style variables). PowerShell is never used.

use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::fs;
use tokio::process::Command;

/// Values exposed to scripts as environment variables, named like Pandora's script variables.
pub struct ScriptContext<'a> {
    pub app: &'a str,
    pub version: &'a str,
    pub repo: Option<&'a str>,
    pub dir: &'a Path,
    pub original_dir: &'a Path,
    pub persist_dir: PathBuf,
    pub global: bool,
    pub pandora_dir: &'a Path,
    pub cache_dir: &'a Path,
    pub architecture: &'a str,
}

pub fn shell_name() -> &'static str {
    if cfg!(windows) {
        "cmd.exe"
    } else if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/bash"
    }
}

/// Script lines from a manifest value (string or array of strings).
pub fn script_lines(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(line)) => vec![line.clone()],
        Some(Value::Array(lines)) => lines
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Lines of one hook from a manifest's `scripts` object.
pub fn hook_lines(manifest: &Value, hook: &str) -> Vec<String> {
    script_lines(
        manifest
            .get("scripts")
            .and_then(|scripts| scripts.get(hook)),
    )
}

/// Runs one hook. Empty hooks are a no-op; dry runs only report what would run.
pub async fn run_hook(
    hook: &str,
    lines: &[String],
    context: &ScriptContext<'_>,
    dry_run: bool,
) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    if dry_run {
        println!(
            "DRY-RUN: would run {hook} for {} with {} ({} line(s)).",
            context.app,
            shell_name(),
            lines.len()
        );
        return Ok(());
    }

    let script_path = std::env::temp_dir().join(format!(
        "pandora-{}-{hook}-{}.{}",
        context.app,
        std::process::id(),
        if cfg!(windows) { "cmd" } else { "sh" }
    ));
    let body = if cfg!(windows) {
        format!("@echo off\r\n{}\r\n", lines.join("\r\n"))
    } else {
        format!("set -e\n{}\n", lines.join("\n"))
    };
    fs::write(&script_path, body)
        .await
        .map_err(|error| format!("could not write {hook} script: {error}"))?;

    let mut command = Command::new(shell_name());
    if cfg!(windows) {
        command.arg("/d").arg("/c");
    }
    command.arg(&script_path);
    command
        .env("app", context.app)
        .env("version", context.version)
        .env("repo", context.repo.unwrap_or_default())
        .env("dir", context.dir)
        .env("original_dir", context.original_dir)
        .env("persist_dir", &context.persist_dir)
        .env("global", if context.global { "true" } else { "false" })
        .env("pandoradir", context.pandora_dir)
        .env("cachedir", context.cache_dir)
        .env("architecture", context.architecture);
    if fs::try_exists(context.dir).await.unwrap_or(false) {
        command.current_dir(context.dir);
    }

    let status = command.status().await;
    let _ = fs::remove_file(&script_path).await;
    let status =
        status.map_err(|error| format!("could not start {} for {hook}: {error}", shell_name()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{hook} script failed with {}",
            status.code().map_or_else(
                || "a signal".to_string(),
                |code| format!("exit code {code}")
            )
        ))
    }
}
