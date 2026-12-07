use crate::cli::commands::{AppArgs, SearchArgs};
use crate::system::runtime::RuntimeLayout;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::fs;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ManifestSummary {
    version: Option<String>,
    description: Option<String>,
    depends: Option<Value>,
}

pub async fn cat(layout: &RuntimeLayout, args: &AppArgs) -> i32 {
    match find_manifest(layout, &args.app).await {
        Ok(path) => match read_json(&path).await {
            Ok(manifest) => match serde_json::to_string_pretty(&manifest) {
                Ok(json) => {
                    println!("{json}");
                    0
                }
                Err(error) => {
                    eprintln!("pandora cat: could not format manifest: {error}");
                    1
                }
            },
            Err(error) => {
                eprintln!("pandora cat: {error}");
                1
            }
        },
        Err(error) => {
            eprintln!("pandora cat: {error}");
            1
        }
    }
}

pub async fn validate(path: &Path) -> i32 {
    let manifest = match read_json(path).await {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("pandora validate: {error}");
            return 1;
        }
    };
    let app = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let issues = super::check::analyze(&app, &manifest);
    let errors = issues
        .iter()
        .filter(|issue| issue.severity == super::check::Severity::Error)
        .count();
    for issue in &issues {
        eprintln!("- {}: {}", issue.severity.name(), issue.message);
    }
    if errors == 0 {
        println!("{} is a valid manifest.", path.display());
        return 0;
    }
    eprintln!(
        "pandora validate: {} has {errors} error(s).",
        path.display()
    );
    1
}

pub async fn depends(layout: &RuntimeLayout, args: &AppArgs) -> i32 {
    let path = match find_manifest(layout, &args.app).await {
        Ok(path) => path,
        Err(error) => {
            eprintln!("pandora depends: {error}");
            return 1;
        }
    };
    let manifest: ManifestSummary = match read_model(&path).await {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("pandora depends: {error}");
            return 1;
        }
    };

    let dependencies = match manifest.depends {
        Some(Value::String(name)) => vec![name],
        Some(Value::Array(names)) => names
            .into_iter()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect(),
        Some(_) => {
            eprintln!("pandora depends: manifest 'depends' must be a string or array of strings.");
            return 1;
        }
        None => Vec::new(),
    };

    if dependencies.is_empty() {
        println!("No direct dependencies.");
    } else {
        for dependency in dependencies {
            println!("{dependency}");
        }
    }
    0
}

pub async fn search(layout: &RuntimeLayout, args: &SearchArgs) -> i32 {
    let query = match args.query.as_deref() {
        Some(query) => match Regex::new(query) {
            Ok(query) => Some(query),
            Err(error) => {
                eprintln!("pandora search: invalid query pattern: {error}");
                return 2;
            }
        },
        None => None,
    };

    let manifests = match repo_manifests(layout).await {
        Ok(manifests) => manifests,
        Err(error) => {
            eprintln!("pandora search: {error}");
            return 1;
        }
    };
    let mut results = BTreeMap::new();

    for (repo, path) in manifests {
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if query.as_ref().is_some_and(|query| !query.is_match(name)) {
            continue;
        }

        let summary: ManifestSummary = match read_model(&path).await {
            Ok(summary) => summary,
            Err(_) => continue,
        };
        results.insert(
            format!("{repo}/{name}"),
            (
                summary.version.unwrap_or_default(),
                summary.description.unwrap_or_default(),
            ),
        );
    }

    if results.is_empty() {
        println!("No matching manifests found.");
        return 0;
    }

    let name_width = results.keys().map(String::len).max().unwrap_or(3).max(3);
    println!("{:<name_width$}  {:<12}  DESCRIPTION", "APP", "VERSION");
    for (name, (version, description)) in results {
        println!("{name:<name_width$}  {version:<12}  {description}");
    }
    0
}

pub async fn find_manifest(layout: &RuntimeLayout, specification: &str) -> Result<PathBuf, String> {
    let (repo, app) = match specification.split_once('/') {
        Some((repo, app)) => {
            if !valid_name(repo) || !valid_name(app) {
                return Err(format!("invalid app or repository name '{specification}'"));
            }
            (Some(repo), app)
        }
        None if valid_name(specification) => (None, specification),
        None => return Err(format!("invalid app name '{specification}'")),
    };

    if let Some(repo) = repo {
        let path = layout
            .repos_dir()
            .join(repo)
            .join("manifests")
            .join(format!("{app}.json"));
        return if fs::try_exists(&path).await.unwrap_or(false) {
            Ok(path)
        } else {
            Err(format!("could not find manifest '{specification}'"))
        };
    }

    let workspace_manifest = layout
        .pandora_dir
        .join("workspace")
        .join(format!("{app}.json"));
    if fs::try_exists(&workspace_manifest).await.unwrap_or(false) {
        return Ok(workspace_manifest);
    }

    for (repo_name, path) in repo_manifests(layout).await? {
        if path.file_stem().and_then(|name| name.to_str()) == Some(app) {
            return Ok(path);
        }
        let _ = repo_name;
    }
    Err(format!("could not find manifest '{app}'"))
}

pub async fn available_manifest_specs(layout: &RuntimeLayout) -> Result<Vec<String>, String> {
    repo_manifests(layout).await.map(|manifests| {
        manifests
            .into_iter()
            .filter_map(|(repo, path)| {
                path.file_stem()
                    .and_then(|name| name.to_str())
                    .map(|name| format!("{repo}/{name}"))
            })
            .collect()
    })
}

pub async fn load_manifest(layout: &RuntimeLayout, specification: &str) -> Result<Value, String> {
    let path = find_manifest(layout, specification).await?;
    read_json(&path).await
}

async fn repo_manifests(layout: &RuntimeLayout) -> Result<Vec<(String, PathBuf)>, String> {
    let repos_dir = layout.repos_dir();
    let mut repos = fs::read_dir(&repos_dir)
        .await
        .map_err(|error| format!("could not read {}: {error}", repos_dir.display()))?;
    let mut manifests = Vec::new();

    while let Some(repo) = repos
        .next_entry()
        .await
        .map_err(|error| format!("could not read {}: {error}", repos_dir.display()))?
    {
        if !repo
            .file_type()
            .await
            .map_err(|error| format!("could not inspect repository: {error}"))?
            .is_dir()
        {
            continue;
        }

        let name = repo.file_name().to_string_lossy().into_owned();
        let manifest_dir = repo.path().join("manifests");
        let Ok(mut entries) = fs::read_dir(&manifest_dir).await else {
            continue;
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| format!("could not read {}: {error}", manifest_dir.display()))?
        {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
            {
                manifests.push((name.clone(), path));
            }
        }
    }

    manifests.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    Ok(manifests)
}

pub(crate) async fn read_json(path: &Path) -> Result<Value, String> {
    let contents = fs::read_to_string(path)
        .await
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    serde_json::from_str(&contents)
        .map_err(|error| format!("invalid JSON in {}: {error}", path.display()))
}

async fn read_model<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let contents = fs::read_to_string(path)
        .await
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    serde_json::from_str(&contents)
        .map_err(|error| format!("invalid manifest {}: {error}", path.display()))
}

use super::valid_name;
