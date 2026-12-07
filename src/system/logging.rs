//! Diagnostic logging built on `tracing`.
//!
//! Two independent outputs share one `tracing` registry:
//! - the console (stderr), colored when the terminal supports it;
//! - an optional log file, always plain text with timestamps.
//!
//! Every setting lives in the Pandora configuration file under a `log-` key:
//!
//! | Key              | Values                                        | Default |
//! | ---------------- | --------------------------------------------- | ------- |
//! | `log-level`      | `off`, `error`, `warn`, `info`, `debug`, `trace` or a filter such as `info,pandora=debug` | `info` |
//! | `log-color`      | `auto`, `always`, `never`                     | `auto`  |
//! | `log-file`       | file path; relative paths are under the Pandora root | unset (no file) |
//! | `log-file-level` | same values as `log-level`                    | `debug` |
//! | `log-rotation`   | `never`, `minutely`, `hourly`, `daily`        | `never` |
//!
//! `PANDORA_LOG` overrides `log-level`, and `--debug` raises the console to `debug`.

use crate::system::runtime::RuntimeLayout;
use serde_json::{Map, Value};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, EnvFilter, Layer};

pub const LEVEL: &str = "log-level";
pub const COLOR: &str = "log-color";
pub const FILE: &str = "log-file";
pub const FILE_LEVEL: &str = "log-file-level";
pub const ROTATION: &str = "log-rotation";

const DEFAULT_LEVEL: &str = "info";
const DEFAULT_FILE_LEVEL: &str = "debug";
const ENV_OVERRIDE: &str = "PANDORA_LOG";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogRotation {
    Never,
    Minutely,
    Hourly,
    Daily,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub level: String,
    pub color: ColorMode,
    pub file: Option<PathBuf>,
    pub file_level: String,
    pub rotation: LogRotation,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            level: DEFAULT_LEVEL.to_string(),
            color: ColorMode::Auto,
            file: None,
            file_level: DEFAULT_FILE_LEVEL.to_string(),
            rotation: LogRotation::Never,
        }
    }
}

impl Settings {
    /// Read and validate the `log-*` keys of a configuration object.
    pub fn from_config(config: &Map<String, Value>) -> Result<Self, String> {
        let mut settings = Self::default();

        if let Some(level) = string(config, LEVEL)? {
            check_filter(LEVEL, &level)?;
            settings.level = level;
        }
        if let Some(level) = string(config, FILE_LEVEL)? {
            check_filter(FILE_LEVEL, &level)?;
            settings.file_level = level;
        }
        if let Some(color) = string(config, COLOR)? {
            settings.color = match color.to_ascii_lowercase().as_str() {
                "auto" => ColorMode::Auto,
                "always" | "true" => ColorMode::Always,
                "never" | "false" => ColorMode::Never,
                _ => return Err(format!("config '{COLOR}' must be auto, always or never")),
            };
        }
        if let Some(rotation) = string(config, ROTATION)? {
            settings.rotation = match rotation.to_ascii_lowercase().as_str() {
                "never" => LogRotation::Never,
                "minutely" => LogRotation::Minutely,
                "hourly" => LogRotation::Hourly,
                "daily" => LogRotation::Daily,
                _ => {
                    return Err(format!(
                        "config '{ROTATION}' must be never, minutely, hourly or daily"
                    ))
                }
            };
        }
        if let Some(file) = string(config, FILE)? {
            if file.trim().is_empty() {
                return Err(format!("config '{FILE}' must not be empty"));
            }
            settings.file = Some(PathBuf::from(file));
        }

        Ok(settings)
    }
}

/// Keeps the background file writer alive; drop it (by returning from `run`) to flush.
pub struct LogGuard {
    _file: Option<WorkerGuard>,
}

/// Install the global subscriber. Call once, before any other work.
pub fn init(layout: &RuntimeLayout, debug: bool) -> LogGuard {
    let (settings, config_error) = match read_config(&layout.config_file) {
        Ok(config) => match Settings::from_config(&config) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error)),
        },
        Err(error) => (Settings::default(), Some(error)),
    };

    let console_filter = if debug {
        EnvFilter::new("debug")
    } else {
        std::env::var(ENV_OVERRIDE)
            .ok()
            .and_then(|value| EnvFilter::try_new(value).ok())
            .unwrap_or_else(|| EnvFilter::new(&settings.level))
    };

    let console = fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(use_color(settings.color))
        .with_target(debug)
        .without_time()
        .with_filter(console_filter);

    let mut file_error = None;
    let (file_layer, file_guard) = match settings.file.as_deref() {
        Some(path) => match file_writer(&layout.pandora_dir, path, settings.rotation) {
            Ok(appender) => {
                let (writer, guard) = tracing_appender::non_blocking(appender);
                let layer = fmt::layer()
                    .with_writer(writer)
                    .with_ansi(false)
                    .with_target(true)
                    .with_thread_ids(true)
                    .with_filter(EnvFilter::new(&settings.file_level));
                (Some(layer), Some(guard))
            }
            Err(error) => {
                file_error = Some(error);
                (None, None)
            }
        },
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(console)
        .with(file_layer)
        .init();

    if let Some(error) = config_error {
        tracing::warn!("logging uses defaults: {error}");
    }
    if let Some(error) = file_error {
        tracing::warn!("log file disabled: {error}");
    }

    LogGuard { _file: file_guard }
}

fn file_writer(
    pandora_dir: &Path,
    path: &Path,
    rotation: LogRotation,
) -> Result<RollingFileAppender, String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        pandora_dir.join(path)
    };
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(pandora_dir);
    let name = path
        .file_name()
        .ok_or_else(|| format!("'{}' is not a file path", path.display()))?;

    let rotation = match rotation {
        LogRotation::Never => Rotation::NEVER,
        LogRotation::Minutely => Rotation::MINUTELY,
        LogRotation::Hourly => Rotation::HOURLY,
        LogRotation::Daily => Rotation::DAILY,
    };
    RollingFileAppender::builder()
        .rotation(rotation)
        .filename_prefix(name.to_string_lossy())
        .build(directory)
        .map_err(|error| format!("could not open {}: {error}", path.display()))
}

fn use_color(mode: ColorMode) -> bool {
    let wanted = match mode {
        ColorMode::Never => false,
        ColorMode::Always => true,
        ColorMode::Auto => {
            std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal()
        }
    };
    wanted && enable_ansi()
}

/// Older Windows consoles need virtual-terminal processing switched on for ANSI colors.
#[cfg(windows)]
fn enable_ansi() -> bool {
    nu_ansi_term::enable_ansi_support().is_ok()
}

#[cfg(not(windows))]
fn enable_ansi() -> bool {
    true
}

fn string(config: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(Value::Bool(value)) => Ok(Some(value.to_string())),
        Some(_) => Err(format!("config '{key}' must be a string")),
    }
}

fn check_filter(key: &str, value: &str) -> Result<(), String> {
    EnvFilter::try_new(value)
        .map(|_| ())
        .map_err(|error| format!("config '{key}' is not a valid level or filter: {error}"))
}

fn read_config(path: &Path) -> Result<Map<String, Value>, String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    match serde_json::from_str(&contents) {
        Ok(Value::Object(config)) => Ok(config),
        Ok(_) => Err(format!("{} must contain a JSON object", path.display())),
        Err(error) => Err(format!("invalid JSON in {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn defaults_when_unset() {
        let settings = Settings::from_config(&Map::new()).unwrap();
        assert_eq!(settings.level, "info");
        assert_eq!(settings.color, ColorMode::Auto);
        assert!(settings.file.is_none());
    }

    #[test]
    fn reads_log_keys() {
        let settings = Settings::from_config(&config(json!({
            "log-level": "warn",
            "log-color": "never",
            "log-file": "logs/pandora.log",
            "log-file-level": "trace",
            "log-rotation": "daily"
        })))
        .unwrap();
        assert_eq!(settings.level, "warn");
        assert_eq!(settings.color, ColorMode::Never);
        assert_eq!(settings.file, Some(PathBuf::from("logs/pandora.log")));
        assert_eq!(settings.file_level, "trace");
        assert_eq!(settings.rotation, LogRotation::Daily);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Settings::from_config(&config(json!({ "log-color": "rainbow" }))).is_err());
        assert!(Settings::from_config(&config(json!({ "log-rotation": "weekly" }))).is_err());
        assert!(Settings::from_config(&config(json!({ "log-level": 3 }))).is_err());
        assert!(Settings::from_config(&config(json!({ "log-level": "=[" }))).is_err());
    }
}
