// `deny` so driver startup can allow one `pre_exec` that calls `setsid`.
#![deny(unsafe_code)]

mod color;
pub mod config;
mod cycle;
pub mod driver;
pub mod error;
mod fsutil;
mod hyprland;
pub mod image;
pub mod ipc;
pub mod limits;
pub mod paths;
pub mod presets;
mod procscan;
pub mod render;
mod rules;
pub mod session;
pub mod watcher;
