use std::path::PathBuf;

use clap::{Args, Subcommand};
use strum::Display;

#[derive(Debug, Subcommand, Display)]
#[strum(serialize_all = "snake_case")]
pub enum CommandInfo {
    #[command(about = "Choose which installed app runs a command (java, python, ...)")]
    Alias(AliasArgs),
    #[command(about = "Use or maintain app repositories")]
    Repo(RepoArgs),
    #[command(about = "Show or clear the download cache")]
    Cache(CacheArgs),
    #[command(about = "Show an app manifest")]
    Cat(AppArgs),
    #[command(about = "Check installed apps for updates (runs 'pandora self check' first)")]
    Check(OptionalAppsArgs),
    #[command(about = "Check the Pandora setup")]
    Checkup,
    #[command(about = "Remove old app versions")]
    Cleanup(AppSelectionArgs),
    #[command(about = "Get or set configuration values")]
    Config(ConfigArgs),
    #[command(about = "Initialize the Pandora instance")]
    Init,
    #[command(about = "Create an app manifest")]
    Create(CreateArgs),
    #[command(about = "List dependencies for an app")]
    Depends(AppArgs),
    #[command(about = "Download a manifest's artifacts")]
    Download(AppSelectionArgs),
    #[command(about = "Export installed apps")]
    Export(ExportArgs),
    #[command(about = "Lock an app at its current version")]
    Lock(AppArgs),
    #[command(about = "Open the homepage of an app")]
    Home(AppArgs),
    #[command(about = "Import app manifests from a file")]
    Import(FileArgs),
    #[command(about = "Show information about an app")]
    Info(AppOptionsArgs),
    #[command(about = "Install apps (in progress)")]
    Install(InstallArgs),
    #[command(about = "List installed apps", alias = "ls")]
    List(ListArgs),
    #[command(about = "Show the path to an installed app")]
    Prefix(PrefixArgs),
    #[command(about = "Validate a manifest against the project schema")]
    Validate(FileArgs),
    #[command(about = "Reset an app to resolve conflicts")]
    Reset(AppArgs),
    #[command(about = "Search available apps", alias = "find", alias = "q")]
    Search(SearchArgs),
    #[command(name = "self", about = "Manage the Pandora instance itself")]
    #[strum(serialize = "self")]
    SelfManage(SelfArgs),
    #[command(about = "Manage app shims")]
    Shim,
    #[command(about = "Show installed app update status")]
    Status(OptionalAppArgs),
    #[command(about = "Unlock updates for an app")]
    Unlock(AppArgs),
    #[command(about = "Uninstall apps")]
    Uninstall(AppSelectionArgs),
    #[command(about = "Update apps; '*' runs 'pandora self update' first (in progress)")]
    Update(UpdateArgs),
    #[command(about = "Show the native Pandora version")]
    Version,
    #[command(about = "Check an app hash or URL with VirusTotal")]
    Virustotal(AppArgs),
    #[command(about = "Locate an app shim or executable")]
    Which(CommandNameArgs),
}

#[derive(Debug, Args)]
pub struct AppArgs {
    #[arg(value_name = "app")]
    pub app: String,
}

#[derive(Debug, Args)]
pub struct AppOptionsArgs {
    #[arg(value_name = "app")]
    pub app: String,
    #[arg(value_name = "option")]
    pub options: Vec<String>,
}

#[derive(Debug, Args)]
pub struct AppSelectionArgs {
    #[arg(value_name = "app")]
    pub apps: Vec<String>,
    #[arg(short = 'g', long = "global")]
    pub global: bool,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    #[arg(value_name = "app")]
    pub apps: Vec<String>,
    #[arg(short = 'g', long = "global")]
    pub global: bool,
    #[arg(
        short = 'c',
        long = "cleanup",
        help = "Remove old versions of the updated apps afterwards"
    )]
    pub cleanup: bool,
    #[arg(
        short = 'C',
        long = "rm-cache",
        help = "Remove cached downloads of the updated apps afterwards"
    )]
    pub rm_cache: bool,
}

impl UpdateArgs {
    pub fn selection(&self) -> AppSelectionArgs {
        AppSelectionArgs {
            apps: self.apps.clone(),
            global: self.global,
        }
    }
}

#[derive(Debug, Args)]
pub struct OptionalAppsArgs {
    #[arg(value_name = "app")]
    pub apps: Vec<String>,
    #[arg(short = 'g', long = "global")]
    pub global: bool,
}

#[derive(Debug, Args)]
pub struct SelfArgs {
    #[command(subcommand)]
    pub operation: SelfOperation,
}

#[derive(Debug, Subcommand)]
pub enum SelfOperation {
    #[command(about = "Get or set Pandora's own settings (stored as 'self-<name>')")]
    Config(ConfigArgs),
    #[command(about = "Update Pandora from its release repository")]
    Update,
    #[command(about = "Check whether a newer Pandora release is available")]
    Check,
    #[command(about = "Remove Pandora's executable, bin link and PATH entry")]
    Uninstall {
        #[arg(short = 'y', long = "yes", help = "Do not ask for confirmation")]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    #[arg(value_name = "app")]
    pub apps: Vec<String>,
    #[arg(short = 'g', long = "global")]
    pub global: bool,
}

#[derive(Debug, Args)]
pub struct OptionalAppArgs {
    #[arg(value_name = "app")]
    pub app: Option<String>,
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    #[arg(value_name = "url")]
    pub url: String,
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    #[arg(value_name = "option")]
    pub options: Vec<String>,
}

#[derive(Debug, Args)]
pub struct FileArgs {
    #[arg(value_name = "file")]
    pub file: PathBuf,
}

#[derive(Debug, Args)]
pub struct CommandNameArgs {
    #[arg(value_name = "command")]
    pub command: String,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    #[arg(value_name = "query")]
    pub query: Option<String>,
    #[arg(short = 'g', long = "global")]
    pub global: bool,
}

#[derive(Debug, Args)]
pub struct PrefixArgs {
    #[arg(value_name = "app")]
    pub app: String,
    #[arg(short = 'g', long = "global")]
    pub global: bool,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[arg(value_name = "query")]
    pub query: Option<String>,
}

#[derive(Debug, Args)]
pub struct CacheArgs {
    #[command(subcommand)]
    pub operation: Option<CacheOperation>,
}

#[derive(Debug, Subcommand)]
pub enum CacheOperation {
    #[command(about = "Show cached artifacts")]
    Show {
        #[arg(value_name = "app")]
        app: Option<String>,
    },
}

#[derive(Debug, Args)]
#[command(subcommand_precedence_over_arg = true)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub operation: Option<ConfigOperation>,
    #[arg(value_name = "name")]
    pub name: Option<String>,
    #[arg(value_name = "value")]
    pub value: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ConfigOperation {
    #[command(alias = "rm", about = "Remove a configuration key", alias = "-")]
    Remove {
        #[arg(value_name = "name")]
        name: String,
    },
}

#[derive(Debug, Args)]
pub struct AliasArgs {
    #[command(subcommand)]
    pub operation: Option<AliasOperation>,
}

#[derive(Debug, Subcommand)]
pub enum AliasOperation {
    #[command(about = "Run <alias> with <app>, or <app>@<version> to pin one installed version")]
    Use {
        alias: String,
        #[arg(value_name = "app[@version]")]
        app: String,
        #[arg(long, help = "Also switch every other alias the app provides")]
        all: bool,
        #[arg(long, short = 'g', help = "Use the globally installed app")]
        global: bool,
    },
    #[command(
        about = "List aliases, or the installed apps that provide one",
        alias = "ls"
    )]
    List { alias: Option<String> },
    #[command(about = "Remove an alias (apps stay installed)", alias = "remove")]
    Rm { alias: String },
}

#[derive(Debug, Args)]
pub struct RepoArgs {
    #[command(subcommand)]
    pub operation: Option<RepoOperation>,
}

#[derive(Debug, Subcommand)]
pub enum RepoOperation {
    #[command(about = "List registered repositories", alias = "ls")]
    List,
    #[command(about = "List known repositories (repos.json)")]
    Known,
    #[command(about = "Register a repository by known name or URL")]
    Register {
        #[arg(value_name = "repo|url")]
        target: String,
    },
    #[command(about = "Pull the latest manifests of registered repositories")]
    Sync {
        #[arg(value_name = "name", help = "Repositories to sync (default: all)")]
        names: Vec<String>,
    },
    #[command(
        about = "Remove a registered repository",
        alias = "rm",
        alias = "unregister"
    )]
    Remove {
        #[arg(value_name = "name")]
        name: String,
    },
    #[command(about = "Maintainer: create a repository")]
    Init {
        #[arg(value_name = "dir", default_value = ".")]
        dir: PathBuf,
        #[arg(long, help = "Repository name (default: the directory name)")]
        name: Option<String>,
        #[arg(short = 'G', long = "no-git", help = "Do not create a git repository")]
        no_git: bool,
    },
    #[command(about = "Maintainer: add an app manifest to the repository")]
    Add {
        #[arg(value_name = "manifest")]
        manifest: PathBuf,
        #[command(flatten)]
        root: RepoRoot,
    },
    #[command(
        hide = true,
        about = "Maintainer/CI: set each manifest's version to the latest release and commit it"
    )]
    Update {
        #[arg(value_name = "app", help = "Apps to update (default: all)")]
        apps: Vec<String>,
        #[arg(
            long,
            help = "Push the new commits to the branch's upstream (token from GITHUB_TOKEN)"
        )]
        push: bool,
        #[command(flatten)]
        root: RepoRoot,
    },
    #[command(about = "Maintainer: check every manifest and report the issues")]
    Check {
        #[arg(short = 'f', long, value_enum, default_value = "text")]
        format: crate::repos::check::Format,
        #[arg(
            short = 'o',
            long,
            value_name = "file",
            help = "Write the report to a file"
        )]
        output: Option<PathBuf>,
        #[command(flatten)]
        root: RepoRoot,
    },
}

#[derive(Debug, Args)]
pub struct RepoRoot {
    #[arg(
        long = "root",
        value_name = "dir",
        default_value = ".",
        help = "Repository root"
    )]
    pub path: PathBuf,
}
