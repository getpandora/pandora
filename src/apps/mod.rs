//! Installed applications: listing, install/update queue, downloads, cache and removal.

pub mod aliases;
mod cache;
mod download;
mod extract;
mod install;
mod list;
mod selection;
mod uninstall;

pub use cache::cache;
pub use download::download;
pub use extract::safe_join;
pub use install::{check, install, update};
pub use list::{list, prefix};
pub use uninstall::{cleanup, uninstall};
