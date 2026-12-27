//! Foreground daemon: Wayland overlay, control socket, and the auto watcher.

use std::path::Path;

use aimborder::config;
use aimborder::error::Result;
use aimborder::ipc;
use aimborder::paths;
use aimborder::session::Session;
use log::info;

use crate::wayland;

pub fn run(config_path: Option<&Path>) -> Result<()> {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .try_init();
    let path = paths::resolve_config_path(config_path)?;
    let loaded = config::load_config(&path)?;
    info!("config {}", path.display());
    let session = Session::new(path, loaded);
    let sock = paths::default_socket_path()?;
    let bound = ipc::bind_socket(&sock)?;
    info!("control socket {}", bound.path.display());
    wayland::run(session, bound)
}
