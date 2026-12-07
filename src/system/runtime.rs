use serde::Deserialize;
use std::env;
use std::fs;
use std::path::PathBuf;
use validator::Validate;

#[derive(Debug, Clone)]
pub struct RuntimeLayout {
    pub pandora_dir: PathBuf,
    pub config_file: PathBuf,
    pub cache_dir: PathBuf,
}

#[derive(Debug, Clone, Default, Deserialize, Validate)]
#[serde(default)]
struct PandoraConfig {
    #[validate(length(min = 1))]
    root_path: Option<String>,
    #[serde(alias = "CACHE_PATH")]
    #[validate(length(min = 1))]
    cache_path: Option<String>,
}

impl RuntimeLayout {
    pub fn discover() -> Self {
        let config_file = env::var_os("PANDORA_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(default_config_file);
        let config = read_config(&config_file);
        let pandora_dir = env::var_os("PANDORA")
            .map(PathBuf::from)
            .or_else(|| config.as_ref()?.root_path.as_ref().map(PathBuf::from))
            .unwrap_or_else(default_data_dir);
        let cache_dir = env::var_os("PANDORA_CACHE")
            .map(PathBuf::from)
            .or_else(|| config.and_then(|config| config.cache_path.map(PathBuf::from)))
            .unwrap_or_else(|| pandora_dir.join("cache"));

        Self {
            pandora_dir: native_separators(pandora_dir),
            config_file: native_separators(config_file),
            cache_dir: native_separators(cache_dir),
        }
    }

    pub fn apps_dir(&self, global: bool) -> Option<PathBuf> {
        if !global {
            return Some(self.pandora_dir.join("apps"));
        }

        env::var_os("PANDORA_GLOBAL")
            .map(PathBuf::from)
            .or_else(default_global_dir)
            .map(|path| path.join("apps"))
    }

    pub fn repos_dir(&self) -> PathBuf {
        self.pandora_dir.join("repos")
    }
}

/// Environment overrides may use `/` on Windows; keep one separator style so paths written
/// to PATH and printed to the console are consistent.
fn native_separators(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        path
    }
}

fn read_config(config_file: &PathBuf) -> Option<PandoraConfig> {
    let contents = fs::read_to_string(config_file).ok()?;
    let config: PandoraConfig = serde_json::from_str(&contents).ok()?;
    config.validate().ok()?;
    Some(config)
}

fn default_config_file() -> PathBuf {
    if let Some(xdg_config) = env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg_config)
            .join("pandora")
            .join("config.json");
    }

    #[cfg(windows)]
    let config_home = user_home().map(|home| home.join(".config"));

    #[cfg(target_os = "macos")]
    let config_home = user_home().map(|home| home.join("Library").join("Application Support"));

    #[cfg(all(unix, not(target_os = "macos")))]
    let config_home = user_home().map(|home| home.join(".config"));

    config_home
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join("pandora")
        .join("config.json")
}

/// `%USERPROFILE%\.pandora` on Windows and `~/.pandora` on Linux and macOS.
fn default_data_dir() -> PathBuf {
    user_home()
        .map(|home| home.join(".pandora"))
        .unwrap_or_else(|| PathBuf::from(".pandora"))
}

fn default_global_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        return env::var_os("PROGRAMDATA").map(|path| PathBuf::from(path).join("pandora"));
    }

    #[cfg(unix)]
    {
        None
    }
}

fn user_home() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
}
