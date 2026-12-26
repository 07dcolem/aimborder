//! Command line. The daemon is a subcommand of this same binary.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use aimborder::config;
use aimborder::error::{Error, Result};
use aimborder::ipc::{self, Request, Response, StatusReport};
use aimborder::limits::DAEMON_WAIT_SECS;
use aimborder::paths;
use aimborder::presets;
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
        println!("border hidden (aimborder is not running)");
        return Ok(());
    };
    exchange(&sock, Request::Hide).map(|_| ())
}

fn quit() -> Result<()> {
    let Some(sock) = running_socket()? else {
        println!("aimborder is not running");
        return Ok(());
    };
    exchange(&sock, Request::Quit).map(|_| ())
}

fn status(config: Option<&Path>, json: bool) -> Result<()> {
    let report = if let Some(sock) = running_socket()? {
        let response = exchange(&sock, Request::Status)?;
        response
            .status
            .ok_or_else(|| Error::new("daemon returned no status"))?
    } else {
        let path = paths::resolve_config_path(config)?;
        let loaded = config::load_config(&path)?;
        Session::new(path, loaded).status_report(false)
    };
    print_status(&report, json)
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
