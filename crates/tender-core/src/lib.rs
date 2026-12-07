pub mod antigravity;
pub mod api;
pub mod batch;
pub mod config;
pub mod credits;
pub mod error;
pub mod guard;
pub mod http;
pub mod image_out;
pub mod lamp;
pub mod ledger;
pub mod models;
pub mod paths;
pub mod snapshot;
pub mod store;
#[doc(hidden)]
pub mod testing;
pub mod waybar;

use anyhow::Result;

/// Everything a command needs: where state lives and how it is configured.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub paths: paths::Paths,
    pub cfg: config::Config,
}

impl Ctx {
    pub fn from_env() -> Result<Self> {
        let paths = paths::Paths::from_env();
        let cfg = config::Config::load(&paths.config_file())?;
        Ok(Self { paths, cfg })
    }
}
