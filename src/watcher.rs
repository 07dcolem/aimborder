//! Hyprland event watcher, with a `/proc` fallback for process rules.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use calloop::channel::Sender;
use log::{info, warn};

use crate::hyprland::{self, HyprClient, HyprEvent};
use crate::limits::{MAX_POLL_MS, MAX_PROC_CMDLINE, MAX_PROC_COMM, MIN_POLL_MS};
use crate::procscan;
use crate::rules::{ObservedProcess, ObservedWindow};
use crate::session::Observation;

#[derive(Debug)]
pub enum WatchMsg {
    Focused(Option<String>),
    Snapshot(Result<Observation, String>),
    /// A window opened, closed, changed title, or took focus.
    WindowsChanged,
    /// Hyprland reloaded its config and dropped runtime keyword changes.
    ConfigReloaded,
}

pub struct WatchControl {
    pub shutdown: Arc<AtomicBool>,
    pub auto_enabled: Arc<AtomicBool>,
    pub poll_ms: Arc<AtomicU64>,
    pub has_process_rules: Arc<AtomicBool>,
    /// The border is on screen. Window events are forwarded even when auto is off.
    pub border_shown: Arc<AtomicBool>,
}

pub fn spawn(control: WatchControl, tx: Sender<WatchMsg>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("aimborder-watch".into())
        .spawn(move || watch_loop(control, tx))
        .expect("failed to start the auto watcher")
}

fn watch_loop(control: WatchControl, tx: Sender<WatchMsg>) {
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok().map(PathBuf::from);
    let signature = hyprland::instance_signature();
    let mut backoff = Duration::from_millis(200);
    while !control.shutdown.load(Ordering::SeqCst) {
        if let (Some(runtime_dir), Some(signature)) = (runtime.as_ref(), signature.as_deref()) {
            match hypr_session(&control, &tx, runtime_dir, signature) {
                Ok(()) => backoff = Duration::from_millis(200),
                Err(err) => {
                    warn!("hyprland watcher: {err}");
                    let _ = tx.send(WatchMsg::Snapshot(Err(err)));
                    sleep_interruptible(&control, backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            }
        } else {
            proc_only_tick(&control, &tx);
            sleep_interruptible(&control, poll_duration(&control));
        }
    }
}

fn hypr_session(
    control: &WatchControl,
    tx: &Sender<WatchMsg>,
    runtime_dir: &std::path::Path,
    signature: &str,
) -> Result<(), String> {
    let command =
        hyprland::command_socket(runtime_dir, signature).map_err(|err| err.to_string())?;
    let events = hyprland::event_socket(runtime_dir, signature).map_err(|err| err.to_string())?;
    let mut stream = hyprland::connect_events(&events).map_err(|err| err.to_string())?;
    info!("watching hyprland events");
    refresh_focus(tx, &command);
    if control.auto_enabled.load(Ordering::SeqCst) {
        send_snapshot(control, tx, Some(&command));
    }
    let mut pending = Vec::new();
    let mut next_poll = std::time::Instant::now();
    while !control.shutdown.load(Ordering::SeqCst) {
        match read_line(&mut stream, &mut pending, Duration::from_millis(200)) {
            LineRead::Line(line) => {
                if let Some(event) = hyprland::parse_event(&line) {
                    handle_event(control, tx, &command, event);
                }
            }
            LineRead::Timeout => {
                if std::time::Instant::now() >= next_poll {
                    refresh_focus(tx, &command);
                    if control.auto_enabled.load(Ordering::SeqCst) {
                        send_snapshot(control, tx, Some(&command));
                    }
                    next_poll = std::time::Instant::now() + poll_duration(control);
                }
            }
            LineRead::Eof => return Err("hyprland event socket closed".into()),
            LineRead::Error(err) => return Err(err),
        }
    }
    Ok(())
}

fn handle_event(
    control: &WatchControl,
    tx: &Sender<WatchMsg>,
    command: &std::path::Path,
    event: HyprEvent,
) {
    match event {
        HyprEvent::FocusedMonitor { name } => {
            let _ = tx.send(WatchMsg::Focused(Some(name)));
        }
        HyprEvent::OpenWindow { .. }
        | HyprEvent::CloseWindow { .. }
        | HyprEvent::Title { .. }
        | HyprEvent::ActiveWindow => {
            if control.auto_enabled.load(Ordering::SeqCst) {
                send_snapshot(control, tx, Some(command));
            }
            if control.border_shown.load(Ordering::SeqCst) {
                let _ = tx.send(WatchMsg::WindowsChanged);
            }
        }
        HyprEvent::ConfigReloaded => {
            let _ = tx.send(WatchMsg::ConfigReloaded);
        }
    }
}

fn refresh_focus(tx: &Sender<WatchMsg>, command: &std::path::Path) {
    match hyprland::exchange_json(command, "j/monitors") {
        Ok(value) => {
            let _ = tx.send(WatchMsg::Focused(hyprland::focused_monitor_name(&value)));
        }
        Err(err) => warn!("j/monitors: {err}"),
    }
}

fn send_snapshot(control: &WatchControl, tx: &Sender<WatchMsg>, command: Option<&std::path::Path>) {
    match build_observation(control, command) {
        Ok(observation) => {
            let _ = tx.send(WatchMsg::Snapshot(Ok(observation)));
        }
        Err(err) => {
            warn!("auto snapshot: {err}");
            let _ = tx.send(WatchMsg::Snapshot(Err(err)));
        }
    }
}

fn build_observation(
    control: &WatchControl,
    command: Option<&std::path::Path>,
) -> Result<Observation, String> {
    let mut windows = Vec::new();
    if let Some(command) = command {
        let value = hyprland::exchange_json(command, "j/clients").map_err(|err| err.to_string())?;
        for client in hyprland::parse_clients(&value) {
            windows.push(window_from_client(&client));
        }
    }
    let want_proc = control.has_process_rules.load(Ordering::SeqCst) || command.is_none();
    let processes = if control.auto_enabled.load(Ordering::SeqCst) && want_proc {
        procscan::scan_processes()
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(|info| ObservedProcess {
                comm: info.comm,
                cmdline: info.cmdline,
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Observation { windows, processes })
}

fn window_from_client(client: &HyprClient) -> ObservedWindow {
    let (process, cmdline) = client
        .pid
        .map(read_pid)
        .unwrap_or_else(|| (String::new(), String::new()));
    ObservedWindow {
        class: client.class.clone(),
        title: client.title.clone(),
        process,
        cmdline,
    }
}

fn read_pid(pid: u32) -> (String, String) {
    let dir = PathBuf::from("/proc").join(pid.to_string());
    let comm = read_capped(&dir.join("comm"), MAX_PROC_COMM as u64)
        .unwrap_or_default()
        .trim()
        .to_string();
    let cmdline = read_capped(&dir.join("cmdline"), MAX_PROC_CMDLINE as u64)
        .unwrap_or_default()
        .replace('\0', " ");
    (comm, cmdline.trim().to_string())
}

fn read_capped(path: &std::path::Path, max_bytes: u64) -> Option<String> {
    let bytes = crate::fsutil::read_limited(path, max_bytes).ok()?;
    String::from_utf8(bytes).ok()
}

fn proc_only_tick(control: &WatchControl, tx: &Sender<WatchMsg>) {
    if !control.auto_enabled.load(Ordering::SeqCst) {
        return;
    }
    send_snapshot(control, tx, None);
}

fn poll_duration(control: &WatchControl) -> Duration {
    let ms = control
        .poll_ms
        .load(Ordering::SeqCst)
        .clamp(MIN_POLL_MS, MAX_POLL_MS);
    Duration::from_millis(ms)
}

fn sleep_interruptible(control: &WatchControl, total: Duration) {
    let slice = Duration::from_millis(50);
    let mut left = total;
    while left > Duration::ZERO && !control.shutdown.load(Ordering::SeqCst) {
        let step = left.min(slice);
        thread::sleep(step);
        left = left.saturating_sub(step);
    }
}

enum LineRead {
    Line(String),
    Timeout,
    Eof,
    Error(String),
}

fn read_line(stream: &mut UnixStream, pending: &mut Vec<u8>, timeout: Duration) -> LineRead {
    if let Some(line) = take_line(pending) {
        return LineRead::Line(line);
    }
    if stream.set_read_timeout(Some(timeout)).is_err() {
        return LineRead::Error("failed to set the hyprland read timeout".into());
    }
    let mut byte = [0_u8; 1];
    loop {
        if let Some(line) = take_line(pending) {
            return LineRead::Line(line);
        }
        match stream.read(&mut byte) {
            Ok(0) => {
                if pending.is_empty() {
                    return LineRead::Eof;
                }
                let line = String::from_utf8_lossy(pending).trim().to_string();
                pending.clear();
                return LineRead::Line(line);
            }
            Ok(_) => {
                pending.push(byte[0]);
                if pending.len() > 65_536 {
                    pending.clear();
                    return LineRead::Error("hyprland event line exceeded 64 KiB".into());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == std::io::ErrorKind::TimedOut
                    || err.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return LineRead::Timeout;
            }
            Err(err) => return LineRead::Error(format!("hyprland event read: {err}")),
        }
    }
}

fn take_line(pending: &mut Vec<u8>) -> Option<String> {
    let pos = pending.iter().position(|byte| *byte == b'\n')?;
    let line = String::from_utf8_lossy(&pending[..pos]).trim().to_string();
    pending.drain(..=pos);
    Some(line)
}
