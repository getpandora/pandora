mod apps;
mod cli;
mod config;
mod repos;
mod self_manage;
mod system;

use clap::Parser;

#[tokio::main]
async fn main() {
    // `bin\<alias>.exe` on Windows is Pandora itself: run the alias's program.
    if let Some(code) = apps::aliases::dispatch() {
        std::process::exit(code);
    }
    let exit_code = cli::app::Pandora::parse().run().await;
    std::process::exit(exit_code);
}
