use crate::cli::commands::{ConfigArgs, ConfigOperation};
use crate::system::runtime::RuntimeLayout;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::Path;
use std::sync::OnceLock;
use tokio::fs;
use validator::Validate;

#[derive(Debug, Default, Deserialize, Validate)]
#[serde(default)]
struct ConfigValidation {
    #[validate(length(min = 1))]
    root_path: Option<String>,
    #[serde(alias = "CACHE_PATH")]
    #[validate(length(min = 1))]
    cache_path: Option<String>,
    #[serde(rename = "self-update-repository", alias = "self_update_repository")]
    #[validate(length(min = 1))]
    self_update_repository: Option<String>,
}

pub async fn initialize(layout: &RuntimeLayout, dry_run: bool) -> Result<(), String> {
    let mut config = load(&layout.config_file).await?;
    let mut changed = false;
    if !config.contains_key("root_path") {
        config.insert(
            "root_path".to_string(),
            Value::String(layout.pandora_dir.to_string_lossy().into_owned()),
        );
        changed = true;
    }
    if !config.contains_key("cache_path") && !config.contains_key("CACHE_PATH") {
        config.insert(
            "cache_path".to_string(),
            Value::String(layout.cache_dir.to_string_lossy().into_owned()),
        );
        changed = true;
    }
    validate_config(&config)?;

    if dry_run {
        if changed {
            println!(
                "DRY-RUN: would initialize configuration at {}.",
                layout.config_file.display()
            );
        } else {
            println!("Configuration is already initialized.");
        }
    } else if changed {
        save(&layout.config_file, config).await?;
        println!(
            "Initialized configuration at {}.",
            layout.config_file.display()
        );
    } else {
        println!("Configuration is already initialized.");
    }
    Ok(())
}

pub async fn run(layout: &RuntimeLayout, args: &ConfigArgs, dry_run: bool) -> i32 {
    run_scoped(layout, args, dry_run, "config", "").await
}

/// `pandora self config`: the same operations, limited to keys named `self-<name>`.
pub async fn run_self(layout: &RuntimeLayout, args: &ConfigArgs, dry_run: bool) -> i32 {
    run_scoped(layout, args, dry_run, "self config", SELF_PREFIX).await
}

const SELF_PREFIX: &str = "self-";

async fn run_scoped(
    layout: &RuntimeLayout,
    args: &ConfigArgs,
    dry_run: bool,
    command: &str,
    prefix: &str,
) -> i32 {
    let mut config = match load(&layout.config_file).await {
        Ok(config) => config,
        Err(error) => {
            eprintln!("pandora {command}: {error}");
            return 1;
        }
    };
    let key = |name: &str| format!("{prefix}{name}");

    match (&args.operation, args.name.as_deref(), args.value.as_deref()) {
        (Some(ConfigOperation::Remove { name }), None, None) => {
            let full = key(name);
            if !config.contains_key(&full) {
                eprintln!("pandora {command}: no value is set for '{name}'.");
                return 1;
            }
            if dry_run {
                println!("DRY-RUN: would remove configuration key '{full}'.");
                return 0;
            }
            config.remove(&full);
            if let Err(error) = save(&layout.config_file, config).await {
                eprintln!("pandora {command}: {error}");
                return 1;
            }
            println!("Removed '{full}'.");
        }
        (None, None, None) => print_values(&config, prefix),
        (None, Some(name), None) => match config.get(&key(name)) {
            Some(value) => println!("{}", display_value(value)),
            None => {
                eprintln!("pandora {command}: no value is set for '{name}'.");
                return 1;
            }
        },
        (None, Some(name), Some(value)) if valid_key(name) => {
            let full = key(name);
            let removing = value.eq_ignore_ascii_case("null");
            if removing {
                config.remove(&full);
            } else {
                config.insert(full.clone(), parse_value(value));
            }

            if let Err(error) = validate_config(&config) {
                eprintln!("pandora {command}: {error}");
                return 1;
            }
            if dry_run {
                if removing {
                    println!("DRY-RUN: would remove configuration key '{full}'.");
                } else if let Some(value) = config.get(&full) {
                    println!("DRY-RUN: would set '{full}' to {}.", display_value(value));
                }
                return 0;
            }
            if let Err(error) = save(&layout.config_file, config).await {
                eprintln!("pandora {command}: {error}");
                return 1;
            }
        }
        _ => {
            eprintln!("Usage: pandora {command} [name] [value] | pandora {command} rm <name>");
            return 2;
        }
    }

    0
}

/// Install-queue settings shared by `config` validation and the install queue.
pub struct QueueSettings {
    pub download_concurrency: usize,
    pub failure_limit: usize,
}

pub const DOWNLOAD_CONCURRENCY: (&str, usize, usize, usize) = ("download-concurrency", 3, 1, 64);
pub const INSTALL_FAILURE_LIMIT: (&str, usize, usize, usize) =
    ("install-failure-limit", 3, 1, 1000);

pub async fn queue_settings(layout: &RuntimeLayout) -> Result<QueueSettings, String> {
    let config = load(&layout.config_file).await?;
    queue_settings_from(&config)
}

fn queue_settings_from(config: &Map<String, Value>) -> Result<QueueSettings, String> {
    Ok(QueueSettings {
        download_concurrency: bounded_integer(config, DOWNLOAD_CONCURRENCY)?,
        failure_limit: bounded_integer(config, INSTALL_FAILURE_LIMIT)?,
    })
}

fn bounded_integer(
    config: &Map<String, Value>,
    (key, default, min, max): (&str, usize, usize, usize),
) -> Result<usize, String> {
    let value = config
        .get(key)
        .or_else(|| config.get(&key.replace('-', "_")));
    let Some(value) = value else {
        return Ok(default);
    };
    value
        .as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .or_else(|| value.as_str().and_then(|text| text.parse::<usize>().ok()))
        .filter(|number| (min..=max).contains(number))
        .ok_or_else(|| format!("config '{key}' must be a whole number from {min} to {max}"))
}

async fn load(path: &Path) -> Result<Map<String, Value>, String> {
    let contents = match fs::read_to_string(path).await {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };

    let value: Value = serde_json::from_str(&contents)
        .map_err(|error| format!("invalid JSON in {}: {error}", path.display()))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))
}

async fn save(path: &Path, config: Map<String, Value>) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid configuration path: {}", path.display()))?;
    fs::create_dir_all(parent)
        .await
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;

    let mut contents = serde_json::to_vec_pretty(&Value::Object(config))
        .map_err(|error| format!("could not serialize configuration: {error}"))?;
    contents.extend_from_slice(b"\r\n");
    fs::write(path, contents)
        .await
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn print_values(config: &Map<String, Value>, prefix: &str) {
    let visible = config
        .iter()
        .filter_map(|(name, value)| name.strip_prefix(prefix).map(|name| (name, value)))
        .collect::<Vec<_>>();
    if visible.is_empty() {
        println!("No configuration values are set.");
        return;
    }

    for (name, value) in visible {
        println!("{name}: {}", display_value(value));
    }
}

fn display_value(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn parse_value(value: &str) -> Value {
    match value.to_ascii_lowercase().as_str() {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match value.parse::<u64>() {
            Ok(number) => Value::Number(number.into()),
            Err(_) => Value::String(value.to_string()),
        },
    }
}

fn valid_key(name: &str) -> bool {
    static KEY: OnceLock<Regex> = OnceLock::new();
    KEY.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$").expect("valid key regex"))
        .is_match(name)
}

fn validate_config(config: &Map<String, Value>) -> Result<(), String> {
    let typed: ConfigValidation = serde_json::from_value(Value::Object(config.clone()))
        .map_err(|error| format!("invalid configuration value: {error}"))?;
    typed
        .validate()
        .map_err(|error| format!("invalid configuration value: {error}"))?;
    queue_settings_from(config)?;
    crate::system::logging::Settings::from_config(config).map(|_| ())
}
