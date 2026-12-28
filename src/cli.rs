//! Command line. The daemon is a subcommand of this same binary.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use aimborder::config;
use aimborder::desktop::{self, HyprIo};
use aimborder::driver::{self, StartOutcome};
use aimborder::error::{Error, Result};
use aimborder::ipc::{self, Request, Response, StatusReport};
use aimborder::limits::DAEMON_WAIT_SECS;
use aimborder::markers::{self, Marker};
use aimborder::paths;
use aimborder::presets;
use aimborder::resize_guard;
use aimborder::session::Session;
use clap::{Parser, Subcommand};

const ABOUT: &str = "\
Screen border overlay for Sinden lightguns on Linux.
AimBorder is not affiliated with, endorsed by, or sponsored by Sinden Technology.";

#[derive(Parser)]
#[command(name = "aimborder", version, about = ABOUT)]
struct Cli {
    /// Config file. The default is $XDG_CONFIG_HOME/aimborder/config.toml.
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the overlay, the control socket, and the optional auto watcher.
    Daemon,
    /// Show the border. Starts the daemon if it is not running.
    Show,
    /// Hide the border. Succeeds if the daemon is not running.
    Hide,
    /// Show the border, or hide it if it is already shown.
    Toggle,
    /// Cycle off, then 16:9, then 4:3, then off.
    Cycle,
    /// Apply a built-in preset and show the border.
    Preset { name: String },
    /// List built-in presets.
    Presets,
    /// Apply a named profile. "default" restores the base config.
    Profile { name: String },
    /// List named profiles from the config file.
    Profiles,
    /// Change live settings. Pass --save to write them into the config file.
    Set {
        #[arg(long, value_name = "HEX")]
        primary_color: Option<String>,
        #[arg(long, value_name = "PCT")]
        primary_width: Option<f32>,
        #[arg(long, value_name = "BOOL", value_parser = parse_bool)]
        outer_enabled: Option<bool>,
        #[arg(long, value_name = "HEX")]
        outer_color: Option<String>,
        #[arg(long, value_name = "PCT")]
        outer_width: Option<f32>,
        #[arg(long, value_name = "16:9|4:3")]
        aspect: Option<String>,
        #[arg(long, value_name = "HEX")]
        sidebar_color: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "clear_image")]
        image: Option<PathBuf>,
        #[arg(long)]
        clear_image: bool,
        #[arg(long, value_name = "TARGET")]
        monitor: Option<String>,
        #[arg(long, value_name = "MS")]
        delay_ms: Option<u64>,
        #[arg(long, value_name = "BOOL", value_parser = parse_bool)]
        auto: Option<bool>,
        #[arg(long)]
        save: bool,
    },
    /// Print daemon status. Does not start the daemon.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Reload the config file in the running daemon.
    Reload,
    /// Stop the running daemon.
    Quit,
    /// Inspect or create the config file.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Control the lightgun driver. The folder comes from the config file.
    Driver {
        #[command(subcommand)]
        action: DriverAction,
    },
    /// Write or remove one overlay marker. Does not start the daemon.
    Marker {
        #[command(subcommand)]
        action: MarkerAction,
    },
}

#[derive(Subcommand)]
enum MarkerAction {
    /// Publish one icon rectangle in global logical pixels.
    Set {
        #[arg(long)]
        monitor: String,
        /// Global logical pixels. Negative values are monitors left of or above the origin.
        #[arg(long, allow_negative_numbers = true)]
        x: i32,
        /// Global logical pixels. Negative values are monitors left of or above the origin.
        #[arg(long, allow_negative_numbers = true)]
        y: i32,
        #[arg(long)]
        width: i32,
        #[arg(long)]
        height: i32,
        /// Process that owns the marker. A dead pid is ignored.
        #[arg(long)]
        pid: u32,
    },
    /// Remove the marker for one monitor.
    Clear {
        #[arg(long)]
        monitor: String,
    },
}

#[derive(Subcommand)]
enum DriverAction {
    /// Start the driver if it is not already running.
    Start,
    /// Stop the driver this program can identify.
    Stop,
    /// Print driver status. Does not start the daemon or the driver.
    Status,
    /// Turn player 1 recoil on or off, or print it.
    ///
    /// This edits `EnableRecoil` in `LightgunMono.exe.config`. When the normal
    /// driver is already running, it is restarted. A stopped driver stays stopped.
    Recoil {
        /// `on`, `off`, or `status`.
        #[arg(value_parser = ["on", "off", "status"])]
        state: String,
    },
    /// Turn player 2 recoil on or off, or flip it.
    ///
    /// This edits `EnableRecoilP2` in `LightgunMono.exe.config`. When the
    /// normal driver is already running, it is restarted. A stopped driver
    /// stays stopped. `EnableRecoil` is left unchanged.
    RecoilP2 {
        /// `on`, `off`, `toggle`, or `status`.
        #[arg(value_parser = ["on", "off", "toggle", "status"])]
        state: String,
    },
    /// Run calibration. The daemon hides AimBorder's border until it finishes.
    Calibrate,
    /// Remember whether per-game auto-show may start the driver.
    ///
    /// When the daemon is running, this updates that flag only. It does not
    /// reload the border.
    Autostart {
        /// `on` or `off`.
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Write a commented default config. Refuses to replace an existing file without --force.
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Print the resolved config path.
    Path,
}

pub fn run() -> Result<()> {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .try_init();
    let cli = Cli::parse();
    let config = cli.config;
    match cli.command {
        Commands::Daemon => crate::daemon::run(config.as_deref()),
        Commands::Show => send_starting(config.as_deref(), Request::Show).map(|_| ()),
        Commands::Hide => hide(),
        Commands::Toggle => send_starting(config.as_deref(), Request::Toggle).map(|_| ()),
        Commands::Cycle => send_starting(config.as_deref(), Request::Cycle).map(|_| ()),
        Commands::Preset { name } => {
            presets::find(&name)?;
            send_starting(config.as_deref(), Request::Preset { name }).map(|_| ())
        }
        Commands::Presets => {
            for name in presets::names() {
                println!("{name}");
            }
            Ok(())
        }
        Commands::Profile { name } => {
            let path = paths::resolve_config_path(config.as_deref())?;
            config::load_config(&path)?.resolve_profile(&name)?;
            send_starting(config.as_deref(), Request::Profile { name }).map(|_| ())
        }
        Commands::Profiles => {
            let path = paths::resolve_config_path(config.as_deref())?;
            for name in config::load_config(&path)?.profile_names() {
                println!("{name}");
            }
            Ok(())
        }
        Commands::Set {
            primary_color,
            primary_width,
            outer_enabled,
            outer_color,
            outer_width,
            aspect,
            sidebar_color,
            image,
            clear_image,
            monitor,
            delay_ms,
            auto,
            save,
        } => {
            let image = image.as_deref().map(utf8_path).transpose()?;
            send_starting(
                config.as_deref(),
                Request::Set {
                    primary_color,
                    primary_width,
                    outer_enabled,
                    outer_color,
                    outer_width,
                    aspect,
                    sidebar_color,
                    image,
                    clear_image,
                    monitor,
                    delay_ms,
                    auto,
                    save,
                },
            )
            .map(|_| ())
        }
        Commands::Status { json } => status(config.as_deref(), json),
        Commands::Reload => {
            let Some(sock) = running_socket()? else {
                return Err(Error::new("aimborder is not running"));
            };
            exchange(&sock, Request::Reload).map(|_| ())
        }
        Commands::Quit => quit(),
        Commands::Config { action } => config_command(config.as_deref(), action),
        Commands::Driver { action } => driver_command(config.as_deref(), action),
        Commands::Marker { action } => marker_command(action),
    }
}

fn config_command(config: Option<&Path>, action: ConfigAction) -> Result<()> {
    let path = paths::resolve_config_path(config)?;
    match action {
        ConfigAction::Init { force } => {
            config::init_config(&path, force)?;
            println!("wrote {}", path.display());
            Ok(())
        }
        ConfigAction::Path => {
            println!("{}", path.display());
            Ok(())
        }
    }
}

fn hide() -> Result<()> {
    let Some(sock) = running_socket()? else {
        restore_resize_if_recorded();
        println!("border hidden (aimborder is not running)");
        return Ok(());
    };
    exchange(&sock, Request::Hide).map(|_| ())
}

/// Crash recovery when the daemon is not running. Does nothing unless a
/// resize record is already on disk, and does not start the daemon.
fn restore_resize_if_recorded() {
    let Ok(state) = paths::state_dir() else {
        return;
    };
    if !resize_guard::record_present(&state) {
        return;
    }
    let Some(link) = desktop::session() else {
        return;
    };
    let mut io = HyprIo::new(&link.socket);
    if let Err(err) = resize_guard::recover(Some(&link.instance), &mut io, &state) {
        log::warn!("could not restore edge resize: {err}");
    }
}

fn marker_command(action: MarkerAction) -> Result<()> {
    let runtime = paths::runtime_dir()?;
    match action {
        MarkerAction::Set {
            monitor,
            x,
            y,
            width,
            height,
            pid,
        } => {
            let marker = Marker {
                monitor,
                x,
                y,
                w: width,
                h: height,
                pid,
            };
            markers::publish(&runtime, &marker)
        }
        MarkerAction::Clear { monitor } => markers::clear(&runtime, &monitor),
    }
}

fn quit() -> Result<()> {
    let Some(sock) = running_socket()? else {
        println!("aimborder is not running");
        return Ok(());
    };
    exchange(&sock, Request::Quit).map(|_| ())
}

fn status(config: Option<&Path>, json: bool) -> Result<()> {
    let report = fetch_status(config)?;
    print_status(&report, json)
}

fn fetch_status(config: Option<&Path>) -> Result<StatusReport> {
    let mut report = if let Some(sock) = running_socket()? {
        let response = exchange(&sock, Request::Status)?;
        response
            .status
            .ok_or_else(|| Error::new("daemon returned no status"))?
    } else {
        let path = paths::resolve_config_path(config)?;
        let loaded = config::load_config(&path)?;
        Session::new(path, loaded).status_report(false)
    };
    if report.driver.is_none() {
        let path = paths::resolve_config_path(config)?;
        let loaded = config::load_config(&path).unwrap_or_default();
        report.driver = Some(driver::query(&loaded.driver));
    }
    Ok(report)
}

fn driver_command(config: Option<&Path>, action: DriverAction) -> Result<()> {
    match action {
        DriverAction::Status => {
            let report = fetch_status(config)?;
            let Some(driver) = report.driver else {
                return Err(Error::new("driver status is unavailable"));
            };
            print_driver(&driver);
            Ok(())
        }
        DriverAction::Recoil { state } => match state.as_str() {
            "status" => {
                let loaded = load_settings(config)?;
                let enabled = driver::read_recoil(&loaded)?;
                println!("{}", if enabled { "on" } else { "off" });
                Ok(())
            }
            "on" | "off" => {
                let enabled = state == "on";
                if let Some(sock) = running_socket()? {
                    return exchange_message(&sock, Request::DriverRecoil { enabled });
                }
                let loaded = load_settings(config)?;
                let update = driver::set_recoil(&loaded, enabled, &|| false)?;
                if let Some(child) = update.child {
                    drop(child);
                }
                println!("{}", driver::recoil_message(enabled, update.restarted));
                Ok(())
            }
            _ => Err(Error::new("recoil state must be on, off, or status")),
        },
        DriverAction::RecoilP2 { state } => {
            if state == "status" {
                let loaded = load_settings(config)?;
                let enabled = driver::read_recoil_p2(&loaded)?;
                println!("{}", if enabled { "on" } else { "off" });
                return Ok(());
            }
            let enabled = match state.as_str() {
                "on" => Some(true),
                "off" => Some(false),
                "toggle" => None,
                _ => {
                    return Err(Error::new(
                        "recoil-p2 state must be on, off, toggle, or status",
                    ))
                }
            };
            if let Some(sock) = running_socket()? {
                return exchange_message(&sock, Request::DriverRecoilP2 { enabled });
            }
            let loaded = load_settings(config)?;
            let update = driver::set_recoil_p2(&loaded, enabled, &|| false)?;
            if let Some(child) = update.child {
                drop(child);
            }
            println!(
                "{}",
                driver::recoil_message(update.enabled, update.restarted)
            );
            Ok(())
        }
        DriverAction::Start => {
            if let Some(sock) = running_socket()? {
                return exchange_message(&sock, Request::DriverStart);
            }
            let loaded = load_settings(config)?;
            match driver::start_normal(&loaded, &|| false)? {
                StartOutcome::Started(child) => {
                    drop(child);
                    println!("driver started");
                }
                StartOutcome::AlreadyRunning => println!("driver is already running"),
            }
            Ok(())
        }
        DriverAction::Stop => {
            if let Some(sock) = running_socket()? {
                return exchange_message(&sock, Request::DriverStop);
            }
            let loaded = load_settings(config)?;
            let message = driver::stop_driver(&loaded)?;
            println!("{message}");
            Ok(())
        }
        DriverAction::Calibrate => {
            let sock = ensure_daemon(config)?;
            exchange_message(&sock, Request::DriverCalibrate)
        }
        DriverAction::Autostart { state } => {
            let enabled = state == "on";
            let path = paths::resolve_config_path(config)?;
            let runtime = paths::runtime_dir()?;
            {
                let _lock = driver::acquire_lock_in(&runtime)?;
                config::write_driver_autostart(&path, enabled)?;
            }
            if let Some(sock) = running_socket()? {
                exchange(&sock, Request::DriverAutostart { enabled })?;
            }
            println!("driver auto-start {}", if enabled { "on" } else { "off" });
            Ok(())
        }
    }
}

fn load_settings(config: Option<&Path>) -> Result<config::DriverSettings> {
    let path = paths::resolve_config_path(config)?;
    Ok(config::load_config(&path)?.driver)
}

fn print_status(status: &StatusReport, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(status)?);
        return Ok(());
    }
    println!("running: {}", status.running);
    println!("visible: {}", status.visible);
    println!("aspect: {}", status.aspect);
    println!("preset: {}", status.preset.as_deref().unwrap_or("-"));
    println!("profile: {}", status.profile.as_deref().unwrap_or("-"));
    println!("monitor: {}", status.monitor);
    println!("primary_color: {}", status.primary_color);
    println!("primary_width: {}", status.primary_width);
    println!("outer_enabled: {}", status.outer_enabled);
    println!("outer_color: {}", status.outer_color);
    println!("outer_width: {}", status.outer_width);
    println!(
        "image_path: {}",
        status.image_path.as_deref().unwrap_or("-")
    );
    println!("auto_enabled: {}", status.auto_enabled);
    println!("auto_matched: {}", status.auto_matched);
    println!("presets: {}", status.presets.join(", "));
    println!("profiles: {}", status.profiles.join(", "));
    if let Some(driver) = &status.driver {
        print_driver(driver);
    }
    Ok(())
}

fn print_driver(driver: &driver::DriverStatus) {
    println!("driver: {}", driver.state);
    println!("driver_autostart: {}", driver.autostart);
    println!("driver_recoil: {}", recoil_word(driver.recoil));
    println!("driver_recoil_p2: {}", recoil_word(driver.recoil_p2));
    if !driver.message.is_empty() {
        println!("driver_message: {}", driver.message);
    }
}

fn recoil_word(recoil: Option<bool>) -> &'static str {
    match recoil {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    }
}

fn exchange_message(sock: &Path, request: Request) -> Result<()> {
    let response = exchange(sock, request)?;
    if let Some(message) = response.message {
        println!("{message}");
    }
    Ok(())
}

fn send_starting(config: Option<&Path>, request: Request) -> Result<Response> {
    let sock = ensure_daemon(config)?;
    exchange(&sock, request)
}

fn exchange(sock: &Path, request: Request) -> Result<Response> {
    let response = ipc::transact_default(sock, &request)?;
    if !response.ok {
        return Err(Error::new(
            response
                .error
                .unwrap_or_else(|| "the daemon rejected the request".to_string()),
        ));
    }
    Ok(response)
}

fn running_socket() -> Result<Option<PathBuf>> {
    let sock = paths::default_socket_path()?;
    if UnixStream::connect(&sock).is_ok() {
        Ok(Some(sock))
    } else {
        Ok(None)
    }
}

fn ensure_daemon(config: Option<&Path>) -> Result<PathBuf> {
    let sock = paths::default_socket_path()?;
    if UnixStream::connect(&sock).is_ok() {
        return Ok(sock);
    }
    let exe =
        std::env::current_exe().map_err(|err| Error::new(format!("current executable: {err}")))?;
    let mut command = Command::new(exe);
    command.arg("daemon");
    if let Some(path) = config {
        command.arg("--config").arg(path);
    }
    command.stdin(Stdio::null());
    command.stdout(Stdio::inherit());
    command.stderr(Stdio::inherit());
    // A new process group so closing this terminal command does not signal the daemon.
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|err| Error::new(format!("start daemon: {err}")))?;
    let deadline = Instant::now() + Duration::from_secs(DAEMON_WAIT_SECS);
    loop {
        if UnixStream::connect(&sock).is_ok() {
            return Ok(sock);
        }
        if let Some(status) = child.try_wait()? {
            return Err(Error::new(format!(
                "daemon exited before the control socket was ready ({status})"
            )));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new("timed out waiting for the aimborder daemon"));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn utf8_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| Error::new("image path is not valid UTF-8"))
}

fn parse_bool(value: &str) -> std::result::Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!("expected a boolean, got {value:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker_coords(argv: &[&str]) -> (i32, i32) {
        let cli = Cli::try_parse_from(argv).unwrap_or_else(|err| panic!("{err}"));
        match cli.command {
            Commands::Marker {
                action: MarkerAction::Set { x, y, .. },
            } => (x, y),
            _ => panic!("expected marker set"),
        }
    }

    #[test]
    fn marker_set_accepts_negative_coordinates() {
        assert_eq!(
            marker_coords(&[
                "aimborder",
                "marker",
                "set",
                "--monitor",
                "DP-1",
                "--x",
                "-100",
                "--y",
                "-20",
                "--width",
                "32",
                "--height",
                "24",
                "--pid",
                "1000",
            ]),
            (-100, -20)
        );
        assert_eq!(
            marker_coords(&[
                "aimborder",
                "marker",
                "set",
                "--monitor",
                "DP-1",
                "--x=-100000",
                "--y=-100000",
                "--width",
                "32",
                "--height",
                "24",
                "--pid",
                "1000",
            ]),
            (-100_000, -100_000)
        );
    }

    #[test]
    fn marker_size_does_not_take_a_leading_hyphen() {
        let result = Cli::try_parse_from([
            "aimborder",
            "marker",
            "set",
            "--monitor",
            "DP-1",
            "--x",
            "0",
            "--y",
            "0",
            "--width",
            "-1",
            "--height",
            "24",
            "--pid",
            "1000",
        ]);
        assert!(result.is_err());
    }

    fn recoil_p2_state(argv: &[&str]) -> String {
        let cli = Cli::try_parse_from(argv).unwrap_or_else(|err| panic!("{err}"));
        match cli.command {
            Commands::Driver {
                action: DriverAction::RecoilP2 { state },
            } => state,
            _ => panic!("expected driver recoil-p2"),
        }
    }

    #[test]
    fn recoil_p2_command_accepts_on_off_toggle_and_status() {
        for state in ["on", "off", "toggle", "status"] {
            assert_eq!(
                recoil_p2_state(&["aimborder", "driver", "recoil-p2", state]),
                state
            );
        }
        assert!(Cli::try_parse_from(["aimborder", "driver", "recoil-p2", "maybe"]).is_err());
        assert!(Cli::try_parse_from(["aimborder", "driver", "recoil", "toggle"]).is_err());
    }
}
