// `deny` so driver startup can allow one `pre_exec` that calls `setsid`.
#![deny(unsafe_code)]

mod color;
pub mod config;
mod cycle;
pub mod desktop;
pub mod driver;
pub mod error;
mod fsutil;
pub mod games;
mod hyprland;
pub mod image;
pub mod ipc;
pub mod limits;
pub mod markers;
pub mod overlay;
pub mod paths;
pub mod presets;
mod procscan;
pub mod render;
pub mod resize_guard;
mod rules;
pub mod session;
pub mod watcher;
