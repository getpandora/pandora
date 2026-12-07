use crate::cli::commands::CommandInfo;
use crate::repos::manifests;
use crate::self_manage::setup;
use crate::system::logging;
use crate::system::runtime::RuntimeLayout;
use crate::{apps, config, repos, self_manage};
use clap::{CommandFactory, Parser};
use std::time::Instant;

#[derive(Debug, Parser)]
#[command(
    name = "pandora",
    version,
    about = "Native cross-platform application manager",
    long_about = None
)]
pub struct Pandora {
    #[command(subcommand)]
    command: Option<CommandInfo>,
    #[arg(
        long = "dry-run",
        short = 'r',
        global = true,
        help = "Preview changes without making them"
    )]
    dry: bool,
    #[arg(long, short = 'd', global = true, help = "Enable debug output")]
    debug: bool,
}

impl Pandora {
    pub async fn run(&self) -> i32 {
        let Some(command) = &self.command else {
            let mut command = Self::command();
            command.print_help().unwrap();
            println!();
            return 0;
        };

        let layout = RuntimeLayout::discover();
        let _log_guard = logging::init(&layout, self.debug);
        let started = Instant::now();
        tracing::debug!("command={command} phase=start dry_run={}", self.dry);
        tracing::debug!(
            "platform={} architecture={}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        tracing::debug!("config={}", layout.config_file.display());
        tracing::debug!("pandora_dir={}", layout.pandora_dir.display());
        tracing::debug!("cache_dir={}", layout.cache_dir.display());
        let status = match command {
            CommandInfo::Config(args) => config::run(&layout, args, self.dry).await,
            CommandInfo::Init => setup::run(&layout, self.dry).await,
            CommandInfo::Cache(args) => apps::cache(&layout, args, self.dry).await,
            CommandInfo::Check(args) => apps::check(&layout, args, self.dry).await,
            CommandInfo::SelfManage(args) => self_manage::run(&layout, args, self.dry).await,
            CommandInfo::Cleanup(args) => apps::cleanup(&layout, args, self.dry).await,
            CommandInfo::Download(args) => apps::download(&layout, args, self.dry).await,
            CommandInfo::Install(args) => apps::install(&layout, args, self.dry).await,
            CommandInfo::List(args) => apps::list(&layout, args).await,
            CommandInfo::Prefix(args) => apps::prefix(&layout, args).await,
            CommandInfo::Validate(args) => manifests::validate(&args.file).await,
            CommandInfo::Uninstall(args) => apps::uninstall(&layout, args, self.dry).await,
            CommandInfo::Update(args) => apps::update(&layout, args, self.dry).await,
            CommandInfo::Repo(args) => repos::run(&layout, args, self.dry).await,
            CommandInfo::Alias(args) => apps::aliases::run(&layout, args, self.dry).await,
            CommandInfo::Cat(args) => manifests::cat(&layout, args).await,
            CommandInfo::Depends(args) => manifests::depends(&layout, args).await,
            CommandInfo::Search(args) => manifests::search(&layout, args).await,
            CommandInfo::Version => {
                if self.dry {
                    eprintln!("pandora version does not support --dry-run.");
                    return 2;
                }
                println!("Pandora Rust version {}", env!("CARGO_PKG_VERSION"));
                0
            }
            other => {
                eprintln!("pandora: '{other}' is not available in the Rust runtime yet.");
                1
            }
        };
        tracing::debug!(
            "command={command} phase=complete exit_code={status} elapsed={:?}",
            started.elapsed()
        );
        status
    }
}
