use crate::system::runtime::RuntimeLayout;
use serde::Deserialize;
use tokio::fs;

#[derive(Deserialize)]
struct SelfUpdateConfig {
    #[serde(rename = "self-update-repository", alias = "self_update_repository")]
    repository: Option<String>,
}

/// `OWNER/REPOSITORY` from `self-update-repository`, or `None` when it is not configured.
async fn repository(layout: &RuntimeLayout) -> Result<Option<(String, String)>, String> {
    let contents = match fs::read_to_string(&layout.config_file).await {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "could not read {}: {error}",
                layout.config_file.display()
            ));
        }
    };
    let config: SelfUpdateConfig = serde_json::from_str(&contents)
        .map_err(|error| format!("invalid JSON in {}: {error}", layout.config_file.display()))?;
    let Some(repository) = config.repository else {
        return Ok(None);
    };
    let (owner, name) = repository
        .split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| {
            "config 'self-update-repository' must use the OWNER/REPOSITORY format".to_string()
        })?;
    Ok(Some((owner.to_string(), name.to_string())))
}

fn not_configured(operation: &str) {
    println!(
        "Pandora self {operation} skipped: set the release repository with 'pandora self config update-repository OWNER/REPOSITORY'."
    );
}

/// `pandora self update`.
pub async fn update(layout: &RuntimeLayout, dry_run: bool) -> Result<(), String> {
    let Some((owner, name)) = repository(layout).await? else {
        not_configured("update");
        return Ok(());
    };
    if dry_run {
        println!("DRY-RUN: would update Pandora from GitHub repository '{owner}/{name}'.");
        return Ok(());
    }

    let executable_name = std::env::current_exe()
        .map_err(|error| format!("could not locate the running Pandora executable: {error}"))?
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "the running Pandora executable has no valid file name".to_string())?
        .to_string();
    let updater = self_update::backends::github::Update::configure()
        .repo_owner(&owner)
        .repo_name(&name)
        .bin_name(&executable_name)
        .current_version(self_update::cargo_crate_version!())
        .show_download_progress(true)
        .show_output(false)
        .no_confirm(true)
        .build_async()
        .map_err(|error| format!("could not configure self update: {error}"))?;
    let status = updater
        .update_async()
        .await
        .map_err(|error| format!("self update from '{owner}/{name}' failed: {error}"))?;
    println!("Pandora is at version {}.", status.version());
    Ok(())
}

/// `pandora self check`: reports whether the latest release is newer than this executable.
pub async fn check(layout: &RuntimeLayout, dry_run: bool) -> Result<(), String> {
    let Some((owner, name)) = repository(layout).await? else {
        not_configured("check");
        return Ok(());
    };
    if dry_run {
        println!(
            "DRY-RUN: would check GitHub repository '{owner}/{name}' for a newer Pandora release."
        );
        return Ok(());
    }

    let current = env!("CARGO_PKG_VERSION");
    let client = reqwest::Client::builder()
        .user_agent(concat!("pandora-native/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("could not create HTTP client: {error}"))?;
    let body = client
        .get(format!(
            "https://api.github.com/repos/{owner}/{name}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("could not query '{owner}/{name}' releases: {error}"))?
        .text()
        .await
        .map_err(|error| format!("could not read '{owner}/{name}' releases: {error}"))?;
    let release: serde_json::Value = serde_json::from_str(&body)
        .map_err(|error| format!("unexpected release response: {error}"))?;
    let latest = release
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "the latest release has no tag".to_string())?
        .trim_start_matches('v');
    let newer = self_update::version::bump_is_greater(current, latest)
        .map_err(|error| format!("could not compare versions {current} and {latest}: {error}"))?;
    if newer {
        println!("Pandora {latest} is available (installed {current}); run 'pandora self update'.");
    } else {
        println!("Pandora {current} is up to date.");
    }
    Ok(())
}
