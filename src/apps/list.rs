use crate::cli::commands::{ListArgs, PrefixArgs};
use crate::system::runtime::RuntimeLayout;
use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokio::fs;

pub async fn list(layout: &RuntimeLayout, args: &ListArgs) -> i32 {
    let Some(apps_dir) = layout.apps_dir(args.global) else {
        eprintln!("pandora list: the global Pandora directory is not configured.");
        return 1;
    };
    let query = match args.query.as_deref() {
        Some(query) => match Regex::new(query) {
            Ok(query) => Some(query),
            Err(error) => {
                eprintln!("pandora list: invalid query pattern: {error}");
                return 2;
            }
        },
        None => None,
    };

    let installed = match installed_apps(&apps_dir).await {
        Ok(apps) => apps,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => {
            eprintln!(
                "pandora list: could not read {}: {error}",
                apps_dir.display()
            );
            return 1;
        }
    };

    let visible: Vec<_> = installed
        .into_iter()
        .filter(|(name, _)| query.as_ref().is_none_or(|query| query.is_match(name)))
        .collect();

    if visible.is_empty() {
        println!("No installed apps found.");
        return 0;
    }

    let name_width = visible
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(3)
        .max(3);
    println!("{:<name_width$}  VERSION", "APP");
    for (name, version) in visible {
        println!("{name:<name_width$}  {version}");
    }
    0
}

pub async fn prefix(layout: &RuntimeLayout, args: &PrefixArgs) -> i32 {
    if !valid_app_name(&args.app) {
        eprintln!("pandora prefix: invalid app name '{}'.", args.app);
        return 2;
    }
    let Some(apps_dir) = layout.apps_dir(args.global) else {
        eprintln!("pandora prefix: the global Pandora directory is not configured.");
        return 1;
    };

    match installed_prefix(&apps_dir, &args.app).await {
        Ok(path) => {
            println!("{}", crate::system::links::display_path(&path).display());
            0
        }
        Err(error) => {
            eprintln!("pandora prefix: {error}");
            1
        }
    }
}

async fn installed_apps(apps_dir: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let mut apps = BTreeMap::new();
    let mut entries = fs::read_dir(apps_dir).await?;

    while let Some(entry) = entries.next_entry().await? {
        let file_type = entry.file_type().await?;
        if !file_type.is_dir() {
            continue;
        }

        let name = entry.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case("pandora") {
            continue;
        }

        let current = entry.path().join("current");
        let Ok(resolved) = fs::canonicalize(&current).await else {
            continue;
        };
        let version = resolved
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unknown".to_string());
        apps.insert(name, version);
    }

    Ok(apps)
}

async fn installed_prefix(apps_dir: &Path, app: &str) -> Result<PathBuf, String> {
    let current = apps_dir.join(app).join("current");
    fs::canonicalize(&current).await.map_err(|error| {
        format!(
            "app '{app}' has no current installation at {}: {error}",
            current.display()
        )
    })
}

fn valid_app_name(name: &str) -> bool {
    static APP_NAME: OnceLock<Regex> = OnceLock::new();
    APP_NAME
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._+-]*$").expect("valid app name regex"))
        .is_match(name)
}
