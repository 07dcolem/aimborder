//! Lightgun driver discovery and process control.
//!
//! The configured value is a folder. The interpreter is always `/usr/bin/mono`,
//! the program name is always `LightgunMono.exe`, and the arguments are a
//! fixed set. Nothing in here shells out or uses `sudo`.
//!
//! A driver started by AimBorder uses its own session, so a short CLI (and the
//! plugin's `timeout` wrapper) can exit without killing it. Standard input is
//! closed. Output goes to a bounded file under the XDG state directory. When a
//! Sinden serial port is present, that session keeps it as the controlling
//! terminal so a later Wine open cannot hang it up. The process is not tied to
//! the daemon: after a daemon restart it is found again by argv, cwd, uid, and
//! start time.
//!
//! Player 1 recoil is the `EnableRecoil` value in `LightgunMono.exe.config`.
//! Player 2 recoil is `EnableRecoilP2`. Changing either rewrites that one
//! digit and, when the normal driver is running, restarts it through the same
//! session launch. No other key is written.

use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use log::warn;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::process::{Pid, PidfdFlags, Signal};
use serde::{Deserialize, Serialize};

use crate::config::DriverSettings;
use crate::error::{Error, Result};
use crate::fsutil;

const MONO: &str = "/usr/bin/mono";
const EXE_NAME: &str = "LightgunMono.exe";
const PROC_ROOT: &str = "/proc";
const LOCK_NAME: &str = "aimborder-driver.lock";
const MAX_PIDS: usize = 8192;
const MAX_CMDLINE: u64 = 65_536;
const MAX_RELEASES: usize = 32;
const MAX_ARGV: usize = 8;
const MESSAGE_CHARS: usize = 240;
const TERM_WAIT: Duration = Duration::from_millis(500);
const KILL_WAIT: Duration = Duration::from_millis(300);
const LOCK_TRIES: u32 = 20;
const LOCK_PAUSE: Duration = Duration::from_millis(20);
const PREPARE_LIMIT: Duration = Duration::from_secs(3);
const SINDEN_VENDOR: u16 = 0x16c0;
const SINDEN_PRODUCTS: &[u16] = &[0x0f38, 0x0f39, 0x0f01, 0x0f02];
const DRIVER_LOG: &str = "driver.log";
const DRIVER_LOG_PREV: &str = "driver.log.1";
const DRIVER_LOG_MAX: u64 = 2 * 1024 * 1024;
const MAX_TTYS: usize = 256;
const SYSFS_WALK: usize = 8;
const CLAIM_WAIT: Duration = Duration::from_secs(2);
const CONFIG_NAME: &str = "LightgunMono.exe.config";
const MAX_DRIVER_CONFIG: u64 = 1024 * 1024;
const ENABLE_RECOIL: &[u8] = b"EnableRecoil";
const ENABLE_RECOIL_P2: &[u8] = b"EnableRecoilP2";

const PC_STANDARD: &[&str] = &["PCversion", "Standard", "Lightgun"];
const PC_UBUNTU: &[&str] = &[
    "PCversion",
    "Ubuntu_Version22_04_Beta",
    "LightgunUbuntu_22_04",
];
const STEAMDECK: &[&str] = &["SteamdeckVersion", "Lightgun"];
const ARM_PI5: &[&str] = &["ARMversion", "Pi5", "Lightgun"];
const ARM_PI: &[&str] = &["ARMversion", "Pi", "Lightgun"];
const DIRECT: &[&str] = &["Lightgun"];
const ROOT_LAYOUT: &[&str] = &[];

static LOCAL_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostArch {
    X86_64,
    Aarch64,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverMode {
    Normal,
    Calibrate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcIdentity {
    pub pid: i32,
    pub starttime: u64,
    pub uid: u32,
    pub mode: DriverMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDriver {
    pub dir: PathBuf,
    dir_dev: u64,
    dir_ino: u64,
    exe: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverStatus {
    pub state: String,
    pub autostart: bool,
    pub message: String,
    /// Player 1 `EnableRecoil`. `null` when the driver config cannot be read.
    #[serde(default)]
    pub recoil: Option<bool>,
    /// Player 2 `EnableRecoilP2`. `null` when the config cannot be read or the key is absent.
    #[serde(default)]
    pub recoil_p2: Option<bool>,
}

#[derive(Debug)]
pub enum StartOutcome {
    Started(Child),
    AlreadyRunning,
}

#[derive(Debug)]
pub struct Spawned {
    pub child: Child,
    pub identity: ProcIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub restart_normal: bool,
}

enum LayoutWalk {
    Missing,
    Found(PathBuf),
    Failed(Error),
}

enum Phase {
    Idle,
    Preparing,
    Live,
}

struct SupervisorInner {
    phase: Phase,
    restart_normal: bool,
    cancel_restart: bool,
    started: Instant,
    ident: Option<ProcIdentity>,
    children: Vec<Child>,
    last_error: String,
}

/// In-memory calibration state. The flock is separate and is not taken here.
pub struct Supervisor {
    inner: Mutex<SupervisorInner>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Idle,
    Pending,
    Ended { restart: bool },
}

/// Cross-process lock for driver start, stop, calibration, and recoil edits.
///
/// The file is created mode `0600` and never chmod'd. An existing inode is
/// used only after lstat, open, and fstat agree.
pub struct DriverLock {
    fd: OwnedFd,
    _local: MutexGuard<'static, ()>,
}

impl Drop for DriverLock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.fd, rustix::fs::FlockOperation::Unlock);
    }
}

pub fn host_arch() -> HostArch {
    if cfg!(target_arch = "x86_64") {
        HostArch::X86_64
    } else if cfg!(target_arch = "aarch64") {
        HostArch::Aarch64
    } else {
        HostArch::Other
    }
}

fn layouts(arch: HostArch) -> Vec<&'static [&'static str]> {
    let pc = [PC_STANDARD, PC_UBUNTU, STEAMDECK];
    let arm = [ARM_PI5, ARM_PI];
    let tail = [DIRECT, ROOT_LAYOUT];
    match arch {
        HostArch::Aarch64 => arm.into_iter().chain(pc).chain(tail).collect(),
        HostArch::X86_64 | HostArch::Other => pc.into_iter().chain(arm).chain(tail).collect(),
    }
}

pub fn query(settings: &DriverSettings) -> DriverStatus {
    query_live(settings, false, "")
}

pub fn query_live(settings: &DriverSettings, calibrating: bool, last_error: &str) -> DriverStatus {
    let Ok(home) = home_dir() else {
        return status(
            "unavailable",
            settings.autostart,
            "HOME is not set",
            None,
            None,
        );
    };
    query_at(
        settings,
        &home,
        host_arch(),
        Path::new(PROC_ROOT),
        calibrating,
        last_error,
    )
}

pub fn query_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    calibrating: bool,
    last_error: &str,
) -> DriverStatus {
    let autostart = settings.autostart;
    let resolved = locate(settings, home, arch);
    let recoil = resolved.as_ref().ok().and_then(read_recoil_optional);
    let recoil_p2 = resolved.as_ref().ok().and_then(read_recoil_p2_optional);
    if calibrating {
        let message = if last_error.is_empty() {
            "Calibration is running. Hold the lightgun's D-pad left, then move the cursor to the bottom right."
        } else {
            last_error
        };
        return status("calibrating", autostart, message, recoil, recoil_p2);
    }
    let resolved = match resolved {
        Ok(resolved) => resolved,
        Err(err) => {
            return status(
                "unavailable",
                autostart,
                &public_locate_message(&err),
                None,
                None,
            );
        }
    };
    match matches_under(proc_root, &resolved, fsutil::current_uid()) {
        Ok(found) => describe_found(&found, autostart, last_error, recoil, recoil_p2),
        Err(err) => status(
            "unavailable",
            autostart,
            &format!("could not check the lightgun driver: {err}"),
            recoil,
            recoil_p2,
        ),
    }
}

fn describe_found(
    found: &[ProcIdentity],
    autostart: bool,
    last_error: &str,
    recoil: Option<bool>,
    recoil_p2: Option<bool>,
) -> DriverStatus {
    if found.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return status(
            "calibrating",
            autostart,
            "Calibration is running. Hold the lightgun's D-pad left, then move the cursor to the bottom right.",
            recoil,
            recoil_p2,
        );
    }
    if found.iter().any(|item| item.mode == DriverMode::Normal) {
        return status("running", autostart, "", recoil, recoil_p2);
    }
    if let Err(err) = mono_ready() {
        return status(
            "unavailable",
            autostart,
            &err.to_string(),
            recoil,
            recoil_p2,
        );
    }
    status("stopped", autostart, last_error, recoil, recoil_p2)
}

fn public_locate_message(err: &Error) -> String {
    let text = err.to_string();
    if text.contains("no lightgun driver found") {
        "No lightgun driver found. Set path under [driver] to the folder that contains LightgunMono.exe.".to_string()
    } else {
        text
    }
}

fn status(
    state: &str,
    autostart: bool,
    message: &str,
    recoil: Option<bool>,
    recoil_p2: Option<bool>,
) -> DriverStatus {
    DriverStatus {
        state: state.to_string(),
        autostart,
        message: plain(message),
        recoil,
        recoil_p2,
    }
}

pub fn locate(settings: &DriverSettings, home: &Path, arch: HostArch) -> Result<ResolvedDriver> {
    match &settings.path {
        Some(raw) => {
            let expanded = expand_driver_path(raw, home)?;
            validate_dir(&expanded)
                .map_err(|err| Error::new(format!("configured driver path is invalid: {err}")))
        }
        None => discover_in(&home.join("Games"), arch),
    }
}

pub fn expand_driver_path(raw: &str, home: &Path) -> Result<PathBuf> {
    if raw == "~" {
        return Ok(home.to_path_buf());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if rest.is_empty() {
            return Ok(home.to_path_buf());
        }
        return Ok(home.join(rest));
    }
    if raw.starts_with('~') {
        return Err(Error::new("driver path may only use a leading ~/"));
    }
    let path = PathBuf::from(raw);
    if path.is_relative() {
        return Err(Error::new("driver path must be absolute or start with ~/"));
    }
    Ok(path)
}

pub fn validate_dir(dir: &Path) -> Result<ResolvedDriver> {
    if dir.as_os_str().is_empty() {
        return Err(Error::new("driver path is empty"));
    }
    let meta =
        fs::symlink_metadata(dir).map_err(|err| Error::new(format!("{}: {err}", dir.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!("{} is a symlink", dir.display())));
    }
    if !meta.is_dir() {
        return Err(Error::new(format!("{} is not a directory", dir.display())));
    }
    let fd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Error::new(format!("{}: {err}", dir.display())))?;
    let stat = fsutil::fstat_fd(&fd)?;
    let exe = dir.join(EXE_NAME);
    let exe_fd = fsutil::open_regular_no_follow(&exe)?;
    drop(exe_fd);
    Ok(ResolvedDriver {
        dir: dir.to_path_buf(),
        dir_dev: stat.st_dev,
        dir_ino: stat.st_ino,
        exe,
    })
}

pub fn discover_in(games: &Path, arch: HostArch) -> Result<ResolvedDriver> {
    let releases = list_releases(games)?;
    let mut found = Vec::new();
    for release in &releases {
        if let Some(driver) = first_in_release(release, arch)? {
            found.push(driver);
        }
    }
    match found.len() {
        0 => Err(Error::new(format!(
            "no lightgun driver found in {}",
            games.display()
        ))),
        1 => Ok(found.remove(0)),
        _ => {
            let listed = found
                .iter()
                .map(|driver| driver.dir.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            Err(Error::new(format!(
                "more than one lightgun driver was found: {listed}. Set path under [driver] to the folder you want"
            )))
        }
    }
}

fn list_releases(games: &Path) -> Result<Vec<PathBuf>> {
    let meta = match fs::symlink_metadata(games) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(Error::new(format!(
                "no lightgun driver found in {}",
                games.display()
            )));
        }
        Err(err) => return Err(Error::new(format!("{}: {err}", games.display()))),
    };
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!("{} is a symlink", games.display())));
    }
    if !meta.is_dir() {
        return Err(Error::new(format!(
            "{} is not a directory",
            games.display()
        )));
    }
    let mut releases = Vec::new();
    let entries = fs::read_dir(games)
        .map_err(|err| Error::new(format!("could not read {}: {err}", games.display())))?;
    for entry in entries {
        let entry = entry
            .map_err(|err| Error::new(format!("could not read {}: {err}", games.display())))?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with("SindenLightgun") {
            continue;
        }
        if !real_dir(&entry.path())? {
            continue;
        }
        releases.push(entry.path());
        if releases.len() > MAX_RELEASES {
            return Err(Error::new(
                "too many lightgun driver folders; set path under [driver]",
            ));
        }
    }
    releases.sort();
    Ok(releases)
}

fn first_in_release(release: &Path, arch: HostArch) -> Result<Option<ResolvedDriver>> {
    let mut roots = named_children(release)?;
    roots.push(release.to_path_buf());
    for root in roots {
        match find_layout(&root, arch)? {
            Some(driver) => return Ok(Some(driver)),
            None => continue,
        }
    }
    Ok(None)
}

fn named_children(release: &Path) -> Result<Vec<PathBuf>> {
    let mut children = Vec::new();
    let entries = fs::read_dir(release)
        .map_err(|err| Error::new(format!("could not read {}: {err}", release.display())))?;
    for entry in entries {
        let entry = entry
            .map_err(|err| Error::new(format!("could not read {}: {err}", release.display())))?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with("SindenLightgun") {
            continue;
        }
        if !real_dir(&entry.path())? {
            continue;
        }
        children.push(entry.path());
        if children.len() > MAX_RELEASES {
            return Err(Error::new(format!(
                "too many folders under {}",
                release.display()
            )));
        }
    }
    children.sort();
    Ok(children)
}

fn real_dir(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(false),
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Ok(false),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(Error::new(format!("{}: {err}", path.display()))),
    }
}

fn find_layout(root: &Path, arch: HostArch) -> Result<Option<ResolvedDriver>> {
    for layout in layouts(arch) {
        match walk_layout(root, layout)? {
            LayoutWalk::Found(dir) => return Ok(Some(validate_dir(&dir)?)),
            LayoutWalk::Missing => continue,
            LayoutWalk::Failed(err) => return Err(err),
        }
    }
    Ok(None)
}

fn walk_layout(root: &Path, parts: &[&str]) -> Result<LayoutWalk> {
    let mut current = root.to_path_buf();
    for part in parts {
        current = current.join(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(LayoutWalk::Missing),
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(LayoutWalk::Missing),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(LayoutWalk::Missing),
            Err(err) => {
                return Ok(LayoutWalk::Failed(Error::new(format!(
                    "{}: {err}",
                    current.display()
                ))));
            }
        }
    }
    let exe = current.join(EXE_NAME);
    match fs::symlink_metadata(&exe) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(LayoutWalk::Missing),
        Ok(meta) if meta.is_file() => Ok(LayoutWalk::Found(current)),
        Ok(_) => Ok(LayoutWalk::Missing),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(LayoutWalk::Missing),
        Err(err) => Ok(LayoutWalk::Failed(Error::new(format!(
            "{}: {err}",
            exe.display()
        )))),
    }
}

pub fn classify_args(args: &[std::ffi::OsString]) -> Option<DriverMode> {
    let mut text = Vec::with_capacity(args.len());
    for arg in args {
        text.push(arg.to_str()?.to_string());
    }
    classify_strings(&text)
}

pub fn classify_strings(args: &[String]) -> Option<DriverMode> {
    if args.is_empty() || args.len() > MAX_ARGV {
        return None;
    }
    let base = Path::new(&args[0]).file_name()?.to_str()?;
    if !matches!(base, "mono" | "mono-sgen" | "mono-service") {
        return None;
    }
    let mut exe_count = 0;
    let mut saw_sdl = false;
    let mut saw_digit = false;
    for arg in &args[1..] {
        if is_exe_token(arg) {
            exe_count += 1;
            continue;
        }
        match arg.as_str() {
            "sdl" => saw_sdl = true,
            "joystick" | "steam" => {}
            other if is_timeout_token(other) => {
                if saw_digit {
                    return None;
                }
                saw_digit = true;
            }
            _ => return None,
        }
    }
    if exe_count != 1 || (saw_digit && !saw_sdl) {
        return None;
    }
    Some(if saw_sdl {
        DriverMode::Calibrate
    } else {
        DriverMode::Normal
    })
}

fn is_timeout_token(value: &str) -> bool {
    (1..=4).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_exe_token(arg: &str) -> bool {
    if arg == EXE_NAME || arg == "./LightgunMono.exe" {
        return true;
    }
    let path = Path::new(arg);
    if !path.is_absolute() {
        return false;
    }
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return false;
    }
    path.file_name().and_then(|name| name.to_str()) == Some(EXE_NAME)
}

pub fn parse_starttime(stat_text: &str) -> Option<u64> {
    let end = stat_text.rfind(')')?;
    let rest = stat_text[end + 1..].trim_start();
    let mut fields = rest.split_whitespace();
    // Field 22 of /proc/pid/stat is starttime. After the comm's closing paren
    // that is index 19: state is 0, starttime is 19.
    fields.nth(19)?.parse().ok()
}

pub fn matches_under(
    proc_root: &Path,
    resolved: &ResolvedDriver,
    uid: u32,
) -> Result<Vec<ProcIdentity>> {
    let entries = fs::read_dir(proc_root)
        .map_err(|err| Error::new(format!("could not read {}: {err}", proc_root.display())))?;
    let mut found = Vec::new();
    let mut seen = 0_usize;
    for entry in entries {
        let entry = entry
            .map_err(|err| Error::new(format!("could not read {}: {err}", proc_root.display())))?;
        let Some(pid) = pid_name(&entry.file_name()) else {
            continue;
        };
        seen += 1;
        if seen > MAX_PIDS {
            return Err(Error::new(
                "could not finish scanning processes; too many entries",
            ));
        }
        if let Some(ident) = match_pid(&entry.path(), pid, resolved, uid)? {
            found.push(ident);
        }
    }
    Ok(found)
}

fn pid_name(name: &std::ffi::OsStr) -> Option<i32> {
    let text = name.to_str()?;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pid: i32 = text.parse().ok()?;
    if pid > 0 {
        Some(pid)
    } else {
        None
    }
}

fn match_pid(
    dir: &Path,
    pid: i32,
    resolved: &ResolvedDriver,
    uid: u32,
) -> Result<Option<ProcIdentity>> {
    let cmdline = match read_proc_file(&dir.join("cmdline"), MAX_CMDLINE) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(err) if skip_proc(err.kind()) => return Ok(None),
        Err(err) => {
            return Err(Error::new(format!(
                "could not read process {pid} command: {err}"
            )))
        }
    };
    let args = split_cmdline(&cmdline);
    let Some(mode) = classify_args(&args) else {
        return Ok(None);
    };
    if !cwd_matches(dir, resolved) {
        return Ok(None);
    }
    if !exe_matches(&args, resolved) {
        return Ok(None);
    }
    let uid_text = match read_proc_file(&dir.join("status"), 65_536) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => return Ok(None),
        Err(err) if skip_proc(err.kind()) => return Ok(None),
        Err(err) => {
            return Err(Error::new(format!(
                "could not read process {pid} status: {err}"
            )))
        }
    };
    if effective_uid(&uid_text) != Some(uid) {
        return Ok(None);
    }
    let stat_text = match read_proc_file(&dir.join("stat"), 65_536) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => return Ok(None),
        Err(err) if skip_proc(err.kind()) => return Ok(None),
        Err(err) => {
            return Err(Error::new(format!(
                "could not read process {pid} stat: {err}"
            )))
        }
    };
    let Some(starttime) = parse_starttime(&stat_text) else {
        return Err(Error::new(format!(
            "could not read the start time of process {pid}"
        )));
    };
    // A zombie still has the old start time until its parent reaps it.
    // It is not a running driver, and stopping must not treat it as one.
    let Some(state) = process_state(&stat_text) else {
        return Err(Error::new(format!(
            "could not read the state of process {pid}"
        )));
    };
    if !is_live_state(state) {
        return Ok(None);
    }
    Ok(Some(ProcIdentity {
        pid,
        starttime,
        uid,
        mode,
    }))
}

fn process_state(stat_text: &str) -> Option<char> {
    let end = stat_text.rfind(')')?;
    let rest = stat_text[end + 1..].trim_start();
    let state = rest.chars().next()?;
    state.is_ascii_alphabetic().then_some(state)
}

fn is_live_state(state: char) -> bool {
    !matches!(state, 'Z' | 'X')
}

fn skip_proc(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::InvalidInput
    )
}

fn split_cmdline(bytes: &[u8]) -> Vec<std::ffi::OsString> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| std::ffi::OsString::from_vec(part.to_vec()))
        .collect()
}

fn cwd_matches(proc_dir: &Path, resolved: &ResolvedDriver) -> bool {
    let cwd = proc_dir.join("cwd");
    let Ok(fd) = rustix::fs::open(
        &cwd,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let Ok(stat) = fsutil::fstat_fd(&fd) else {
        return false;
    };
    stat.st_dev == resolved.dir_dev && stat.st_ino == resolved.dir_ino
}

fn exe_matches(args: &[std::ffi::OsString], resolved: &ResolvedDriver) -> bool {
    let Some(token) = args.iter().find_map(|arg| {
        let text = arg.to_str()?;
        is_exe_token(text).then_some(text)
    }) else {
        return false;
    };
    if token == EXE_NAME || token == "./LightgunMono.exe" {
        return fsutil::open_regular_no_follow(&resolved.exe).is_ok();
    }
    absolute_exe_matches(Path::new(token), resolved)
}

fn absolute_exe_matches(path: &Path, resolved: &ResolvedDriver) -> bool {
    if fsutil::open_regular_no_follow(path).is_err() {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(fd) = rustix::fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let Ok(stat) = fsutil::fstat_fd(&fd) else {
        return false;
    };
    stat.st_dev == resolved.dir_dev && stat.st_ino == resolved.dir_ino
}

fn effective_uid(text: &str) -> Option<u32> {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("Uid:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let _real = parts.next()?;
        return parts.next()?.parse().ok();
    }
    None
}

fn read_proc_file(path: &Path, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let fd = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) | Err(rustix::io::Errno::SRCH) => return Ok(None),
        Err(rustix::io::Errno::ACCESS) => {
            return Err(io::Error::new(ErrorKind::PermissionDenied, "permission"));
        }
        Err(err) => return Err(io::Error::from_raw_os_error(err.raw_os_error())),
    };
    let stat =
        rustix::fs::fstat(&fd).map_err(|err| io::Error::from_raw_os_error(err.raw_os_error()))?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "process entry is not a regular file",
        ));
    }
    if stat.st_size < 0 || stat.st_size as u64 > max_bytes {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "process entry is too large",
        ));
    }
    let mut file = File::from(fd);
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "process entry is too large",
        ));
    }
    Ok(Some(buf))
}

pub fn acquire_lock_in(runtime: &Path) -> Result<DriverLock> {
    let local = LOCAL_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    match open_lock(runtime) {
        Ok(fd) => Ok(DriverLock { fd, _local: local }),
        Err(err) => {
            drop(local);
            Err(err)
        }
    }
}

fn open_lock(runtime: &Path) -> Result<OwnedFd> {
    let parent = fs::symlink_metadata(runtime)
        .map_err(|err| Error::new(format!("{}: {err}", runtime.display())))?;
    if parent.file_type().is_symlink() || !parent.is_dir() {
        return Err(Error::new(format!(
            "{} is not a real directory",
            runtime.display()
        )));
    }
    let path = runtime.join(LOCK_NAME);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(Error::new(format!("{} is a symlink", path.display())));
        }
    }
    let fd = fsutil::with_private_umask(|| {
        rustix::fs::open(
            &path,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
    });
    let fd = match fd {
        Ok(fd) => fd,
        Err(rustix::io::Errno::EXIST) => rustix::fs::open(
            &path,
            OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| Error::new(format!("driver lock: {err}")))?,
        Err(err) => return Err(Error::new(format!("driver lock: {err}"))),
    };
    check_lock_fd(&fd, &path)?;
    flock_wait(&fd)?;
    Ok(fd)
}

fn check_lock_fd(fd: &OwnedFd, path: &Path) -> Result<()> {
    let stat = fsutil::fstat_fd(fd)?;
    let path_stat =
        rustix::fs::lstat(path).map_err(|err| Error::new(format!("driver lock: {err}")))?;
    let regular = FileType::from_raw_mode(stat.st_mode).is_file();
    let same = stat.st_dev == path_stat.st_dev && stat.st_ino == path_stat.st_ino;
    if !regular
        || stat.st_uid != fsutil::current_uid()
        || stat.st_nlink != 1
        || fsutil::mode_bits(stat.st_mode) != 0o600
        || !same
    {
        return Err(Error::new(
            "driver lock is not a private regular file owned by this user",
        ));
    }
    Ok(())
}

fn flock_wait(fd: &OwnedFd) -> Result<()> {
    for _ in 0..LOCK_TRIES {
        match rustix::fs::flock(fd, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(()),
            Err(rustix::io::Errno::AGAIN) => {
                thread::sleep(LOCK_PAUSE);
            }
            Err(err) => return Err(Error::new(format!("driver lock: {err}"))),
        }
    }
    Err(Error::new("driver operation in progress"))
}

fn mono_ready() -> Result<()> {
    let meta = fs::metadata(MONO).map_err(|_| Error::new("/usr/bin/mono was not found"))?;
    if !meta.is_file() {
        return Err(Error::new("/usr/bin/mono is not a file"));
    }
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(Error::new("/usr/bin/mono is not executable"));
    }
    Ok(())
}

pub fn spawn_detached(program: &Path, args: &[&str], cwd: &Path) -> Result<Child> {
    spawn_process(program, args, cwd, None, None)
}

fn spawn_driver(resolved: &ResolvedDriver, mode: DriverMode) -> Result<Spawned> {
    mono_ready()?;
    let mut args = vec![resolved
        .exe
        .to_str()
        .ok_or_else(|| Error::new("driver path is not valid UTF-8"))?];
    if mode == DriverMode::Calibrate {
        args.push("sdl");
    }
    let port = current_sinden_port();
    let log_file = match open_driver_log() {
        Ok(file) => Some(file),
        Err(err) => {
            warn!("lightgun driver log: {err}; discarding driver output");
            None
        }
    };
    let mut child = spawn_process(
        Path::new(MONO),
        &args,
        &resolved.dir,
        port.as_deref(),
        log_file,
    )?;
    match child.try_wait() {
        Ok(Some(status)) => {
            return Err(Error::new(format!(
                "lightgun driver exited immediately ({status})"
            )));
        }
        Ok(None) => {}
        Err(err) => return Err(Error::new(format!("lightgun driver: {err}"))),
    }
    let identity = identity_of(&child, mode)?;
    Ok(Spawned { child, identity })
}

fn spawn_process(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    port: Option<&Path>,
    log_file: Option<File>,
) -> Result<Child> {
    if !program.is_absolute() {
        return Err(Error::new("driver program path must be absolute"));
    }
    let port_c = match port {
        Some(path) => Some(
            CString::new(path.as_os_str().as_bytes())
                .map_err(|_| Error::new("serial port path is not valid"))?,
        ),
        None => None,
    };
    let mut status_write = None;
    let mut status_read = None;
    if port_c.is_some() {
        let (read_end, write_end) =
            UnixStream::pair().map_err(|err| Error::new(format!("driver status pipe: {err}")))?;
        status_write = Some(WriteEnd::new(write_end));
        status_read = Some(read_end);
    }
    let status_fd = status_write.as_ref().map(|end| end.fd());
    let (stdout, stderr) = log_stdio(log_file);
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    // `setsid` creates the session and the process group. Do not also call
    // `process_group`: that would make the child a group leader and `setsid`
    // would then fail.
    arm_new_session(&mut command, port_c, status_fd);
    let spawned = command.spawn();
    drop(status_write);
    let child = spawned.map_err(|err| Error::new(format!("start lightgun driver: {err}")))?;
    if let Some(port_path) = port {
        match status_read.as_mut().and_then(read_claim_status) {
            Some(1) => {}
            _ => warn!(
                "could not claim {} as the controlling terminal; starting the driver without it",
                port_path.display()
            ),
        }
    }
    Ok(child)
}

fn log_stdio(log_file: Option<File>) -> (Stdio, Stdio) {
    let Some(file) = log_file else {
        return (Stdio::null(), Stdio::null());
    };
    match file.try_clone() {
        Ok(err_file) => (Stdio::from(file), Stdio::from(err_file)),
        Err(err) => {
            warn!("lightgun driver log: {err}; discarding driver output");
            (Stdio::null(), Stdio::null())
        }
    }
}

struct WriteEnd(Option<RawFd>);

impl WriteEnd {
    fn new(stream: UnixStream) -> Self {
        Self(Some(stream.into_raw_fd()))
    }

    fn fd(&self) -> RawFd {
        self.0.expect("status write end is open")
    }
}

impl Drop for WriteEnd {
    fn drop(&mut self) {
        if let Some(fd) = self.0.take() {
            close_raw(fd);
        }
    }
}

#[allow(unsafe_code)]
fn close_raw(fd: RawFd) {
    // SAFETY: `fd` is the write end of a socket pair this process created.
    unsafe {
        drop(OwnedFd::from_raw_fd(fd));
    }
}

#[allow(unsafe_code)]
fn arm_new_session(command: &mut Command, port: Option<CString>, status: Option<RawFd>) {
    // SAFETY: this runs in the forked child, after stdio is in place and
    // before exec. The closure only calls `setsid`, `open`, `ioctl`, and
    // `write`. The port path is already a `CString`. A failed terminal claim
    // does not cancel exec.
    unsafe {
        command.pre_exec(move || child_session(port.as_deref(), status));
    }
}

fn child_session(port: Option<&CStr>, status: Option<RawFd>) -> io::Result<()> {
    rustix::process::setsid().map_err(rustix_io)?;
    if let Some(port) = port {
        let claimed = claim_controlling_tty(port);
        if let Some(fd) = status {
            write_status(fd, u8::from(claimed));
        }
    }
    Ok(())
}

fn rustix_io(err: rustix::io::Errno) -> io::Error {
    io::Error::from_raw_os_error(err.raw_os_error())
}

/// Open `port` without `O_NOCTTY` or `O_CLOEXEC`, then `TIOCSCTTY`.
///
/// Opening a terminal in a session that has none can already make it the
/// controlling terminal, and the following `TIOCSCTTY` then returns `EPERM`.
/// That still counts: the descriptor stays open across exec so the kernel
/// does not drop the terminal when this process is the only holder.
fn claim_controlling_tty(port: &CStr) -> bool {
    let fd = match rustix::fs::open(port, OFlags::RDONLY, Mode::empty()) {
        Ok(fd) => fd,
        Err(_) => return false,
    };
    if rustix::process::ioctl_tiocsctty(&fd).is_ok() || tty_is_our_session(&fd) {
        std::mem::forget(fd);
        return true;
    }
    false
}

fn tty_is_our_session(fd: &OwnedFd) -> bool {
    let Ok(ours) = rustix::process::getsid(None) else {
        return false;
    };
    let Ok(tty_sid) = rustix::termios::tcgetsid(fd) else {
        return false;
    };
    ours == tty_sid
}

#[allow(unsafe_code)]
fn write_status(fd: RawFd, byte: u8) {
    // SAFETY: `fd` is the inherited write end of the parent's socket pair.
    // `borrow_raw` does not take ownership, so exec still sees the descriptor
    // and closes it via `CLOEXEC`.
    let borrowed = unsafe { rustix::fd::BorrowedFd::borrow_raw(fd) };
    let _ = rustix::io::write(borrowed, &[byte]);
}

fn read_claim_status(stream: &mut UnixStream) -> Option<u8> {
    stream.set_read_timeout(Some(CLAIM_WAIT)).ok()?;
    let mut buf = [0_u8; 1];
    match stream.read(&mut buf) {
        Ok(1) => Some(buf[0]),
        _ => None,
    }
}

fn current_sinden_port() -> Option<PathBuf> {
    let class = Path::new("/sys/class/tty");
    let names = find_sinden_ttys(class);
    if names.is_empty() {
        warn!(
            "no Sinden lightgun on a ttyACM device (USB 16c0:0f38/0f39/0f01/0f02); starting the driver without claiming a controlling terminal"
        );
        return None;
    }
    if names.len() > 1 {
        warn!(
            "found {} Sinden lightgun serial ports; claiming /dev/{} only",
            names.len(),
            names[0]
        );
    }
    let path = Path::new("/dev").join(&names[0]);
    if real_char_device(&path) {
        return Some(path);
    }
    warn!(
        "{} is not a character device; starting the driver without claiming a controlling terminal",
        path.display()
    );
    None
}

#[cfg(test)]
fn resolve_sinden_port(class_tty: &Path, dev_dir: &Path) -> Option<PathBuf> {
    let name = find_sinden_ttys(class_tty).into_iter().next()?;
    let path = dev_dir.join(name);
    real_char_device(&path).then_some(path)
}

fn find_sinden_ttys(class_tty: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(class_tty) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_acm_name(&name) {
            names.push(name);
        }
        if names.len() >= MAX_TTYS {
            break;
        }
    }
    names.sort_by_key(|name| acm_index(name));
    names.retain(|name| tty_is_sinden(class_tty, name));
    names
}

fn is_acm_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("ttyACM") else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 4 && rest.bytes().all(|byte| byte.is_ascii_digit())
}

fn acm_index(name: &str) -> u32 {
    name.trim_start_matches("ttyACM")
        .parse()
        .unwrap_or(u32::MAX)
}

fn tty_is_sinden(class_tty: &Path, name: &str) -> bool {
    // `{root}/class/tty/<name>`. The USB tree lives under that same root.
    let Some(sysfs_root) = class_tty.parent().and_then(Path::parent) else {
        return false;
    };
    let Some(device) = device_dir(&class_tty.join(name), sysfs_root) else {
        return false;
    };
    if directory_is_sinden(&device) {
        return true;
    }
    let mut current = device;
    for _ in 0..SYSFS_WALK {
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current || parent.as_os_str().is_empty() || parent == Path::new("/") {
            break;
        }
        current = parent.to_path_buf();
        if directory_is_sinden(&current) {
            return true;
        }
    }
    false
}

fn device_dir(tty: &Path, sysfs_root: &Path) -> Option<PathBuf> {
    // `/sys/class/tty/ttyACM0` is a symlink into `/sys/devices/.../tty/ttyACM0`,
    // and `device` is relative to that resolved directory (`../../../1-2.2:1.0`).
    // Joining the link text onto the class path collapses to `/sys/1-2.2:1.0`.
    let canonical = fs::canonicalize(tty.join("device")).ok()?;
    if !fs::symlink_metadata(&canonical).ok()?.is_dir() {
        return None;
    }
    let root = fs::canonicalize(sysfs_root).ok()?;
    if !canonical.starts_with(&root) {
        return None;
    }
    Some(canonical)
}

fn directory_is_sinden(dir: &Path) -> bool {
    ids_are_sinden(dir) || uevent_is_sinden(&dir.join("uevent"))
}

fn ids_are_sinden(dir: &Path) -> bool {
    let Some(vendor) = read_text(&dir.join("idVendor"), 16) else {
        return false;
    };
    let Some(product) = read_text(&dir.join("idProduct"), 16) else {
        return false;
    };
    match (parse_hex_id(&vendor), parse_hex_id(&product)) {
        (Some(vendor), Some(product)) => is_sinden_ids(vendor, product),
        _ => false,
    }
}

fn is_sinden_ids(vendor: u16, product: u16) -> bool {
    vendor == SINDEN_VENDOR && SINDEN_PRODUCTS.contains(&product)
}

fn uevent_is_sinden(path: &Path) -> bool {
    let Some(text) = read_text(path, 4096) else {
        return false;
    };
    for line in text.split(['\n', '\0']) {
        let Some(rest) = line.strip_prefix("PRODUCT=") else {
            continue;
        };
        let mut parts = rest.split('/');
        let vendor = parts.next().unwrap_or("");
        let product = parts.next().unwrap_or("");
        let (Some(vendor), Some(product)) = (parse_hex_id(vendor), parse_hex_id(product)) else {
            return false;
        };
        return is_sinden_ids(vendor, product);
    }
    false
}

fn parse_hex_id(text: &str) -> Option<u16> {
    let text = text.trim();
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(text, 16).ok()
}

fn read_text(path: &Path, max: usize) -> Option<String> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let stat = fsutil::fstat_fd(&fd).ok()?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return None;
    }
    let mut file = File::from(fd);
    let mut buf = vec![0_u8; max.saturating_add(1)];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    if filled > max {
        return None;
    }
    buf.truncate(filled);
    String::from_utf8(buf).ok()
}

fn real_char_device(path: &Path) -> bool {
    let Ok(stat) = rustix::fs::lstat(path) else {
        return false;
    };
    FileType::from_raw_mode(stat.st_mode).is_char_device()
}

fn open_driver_log() -> Result<File> {
    open_driver_log_in(&crate::paths::state_dir()?)
}

fn open_driver_log_in(dir: &Path) -> Result<File> {
    ensure_state_dir(dir)?;
    let path = dir.join(DRIVER_LOG);
    let previous = dir.join(DRIVER_LOG_PREV);
    bound_driver_log(&path, &previous)?;
    open_log_file(&path)
}

fn ensure_state_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Ok(meta) = fs::symlink_metadata(parent) {
                if meta.file_type().is_symlink() {
                    return Err(Error::new(format!("{} is a symlink", parent.display())));
                }
            }
        }
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(Error::new(format!("{} is a symlink", path.display())));
        }
    }
    fsutil::ensure_private_dir(path)
}

/// Keep `driver.log` from growing without a bound.
///
/// A log over 2 MiB is renamed to `driver.log.1`, replacing a previous regular
/// file of that name. A symlink, or anything else that is not a regular file,
/// is left alone and the live log is truncated instead.
fn bound_driver_log(path: &Path, previous: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(Error::new(format!("{}: {err}", path.display()))),
    };
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!("{} is a symlink", path.display())));
    }
    if !meta.is_file() {
        return Err(Error::new(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if meta.len() <= DRIVER_LOG_MAX {
        return Ok(());
    }
    match fs::symlink_metadata(previous) {
        Ok(old) if old.file_type().is_symlink() || !old.is_file() => truncate_regular(path),
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(Error::new(format!("{}: {err}", previous.display())))
        }
        Ok(_) | Err(_) => {
            fs::rename(path, previous).map_err(|err| Error::new(format!("driver log: {err}")))
        }
    }
}

fn truncate_regular(path: &Path) -> Result<()> {
    let fd = rustix::fs::open(
        path,
        OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Error::new(format!("{}: {err}", path.display())))?;
    let stat = fsutil::fstat_fd(&fd)?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return Err(Error::new(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    rustix::fs::ftruncate(&fd, 0).map_err(|err| Error::new(format!("driver log: {err}")))
}

fn open_log_file(path: &Path) -> Result<File> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(Error::new(format!("{} is a symlink", path.display())));
        }
        if !meta.is_file() {
            return Err(Error::new(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
    }
    let fd = fsutil::with_private_umask(|| {
        rustix::fs::open(
            path,
            OFlags::WRONLY
                | OFlags::CREATE
                | OFlags::APPEND
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
    })
    .map_err(|err| Error::new(format!("{}: {err}", path.display())))?;
    let stat = fsutil::fstat_fd(&fd)?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return Err(Error::new(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if stat.st_uid != fsutil::current_uid() || stat.st_nlink != 1 {
        return Err(Error::new(format!(
            "{} is not a private regular file",
            path.display()
        )));
    }
    if fsutil::mode_bits(stat.st_mode) != 0o600 {
        rustix::fs::fchmod(&fd, Mode::from_bits_truncate(0o600))
            .map_err(|err| Error::new(format!("driver log: {err}")))?;
        let again = fsutil::fstat_fd(&fd)?;
        if fsutil::mode_bits(again.st_mode) != 0o600 || again.st_nlink != 1 {
            return Err(Error::new(format!(
                "{} could not be kept at mode 0600",
                path.display()
            )));
        }
    }
    if stat.st_size < 0 || stat.st_size as u64 > DRIVER_LOG_MAX {
        rustix::fs::ftruncate(&fd, 0).map_err(|err| Error::new(format!("driver log: {err}")))?;
    }
    let mut flags =
        rustix::fs::fcntl_getfl(&fd).map_err(|err| Error::new(format!("driver log: {err}")))?;
    flags.remove(OFlags::NONBLOCK);
    rustix::fs::fcntl_setfl(&fd, flags).map_err(|err| Error::new(format!("driver log: {err}")))?;
    Ok(File::from(fd))
}

fn identity_of(child: &Child, mode: DriverMode) -> Result<ProcIdentity> {
    let pid = i32::try_from(child.id()).map_err(|_| Error::new("driver pid is out of range"))?;
    let stamp = read_stamp(Path::new(PROC_ROOT), pid)?
        .ok_or_else(|| Error::new("lightgun driver disappeared after start"))?;
    Ok(ProcIdentity {
        pid,
        starttime: stamp.0,
        uid: stamp.1,
        mode,
    })
}

fn read_stamp(proc_root: &Path, pid: i32) -> Result<Option<(u64, u32, char)>> {
    if pid <= 0 {
        return Ok(None);
    }
    let dir = proc_root.join(pid.to_string());
    let stat_text = match read_proc_file(&dir.join("stat"), 65_536) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => return Ok(None),
        Err(err) if skip_proc(err.kind()) => return Ok(None),
        Err(err) => return Err(Error::new(format!("process {pid}: {err}"))),
    };
    let status = match read_proc_file(&dir.join("status"), 65_536) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => return Ok(None),
        Err(err) if skip_proc(err.kind()) => return Ok(None),
        Err(err) => return Err(Error::new(format!("process {pid}: {err}"))),
    };
    let starttime = parse_starttime(&stat_text)
        .ok_or_else(|| Error::new(format!("process {pid} has no start time")))?;
    let state = process_state(&stat_text)
        .ok_or_else(|| Error::new(format!("process {pid} has no state")))?;
    let uid =
        effective_uid(&status).ok_or_else(|| Error::new(format!("process {pid} has no uid")))?;
    Ok(Some((starttime, uid, state)))
}

pub fn signal_if_same(proc_root: &Path, ident: &ProcIdentity, signal: Signal) -> Result<bool> {
    if !stamp_matches(proc_root, ident)? {
        return Ok(false);
    }
    let Some(pid) = Pid::from_raw(ident.pid) else {
        return Ok(false);
    };
    let fd = match rustix::process::pidfd_open(pid, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::SRCH) => return Ok(false),
        Err(err) => return Err(Error::new(format!("pidfd: {err}"))),
    };
    if !stamp_matches(proc_root, ident)? {
        return Ok(false);
    }
    match rustix::process::pidfd_send_signal(&fd, signal) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::SRCH) => Ok(false),
        Err(err) => Err(Error::new(format!("signal lightgun driver: {err}"))),
    }
}

fn stamp_matches(proc_root: &Path, ident: &ProcIdentity) -> Result<bool> {
    match read_stamp(proc_root, ident.pid)? {
        Some((starttime, uid, state)) => {
            Ok(starttime == ident.starttime && uid == ident.uid && is_live_state(state))
        }
        None => Ok(false),
    }
}

pub fn stop_matches(proc_root: &Path, resolved: &ResolvedDriver, uid: u32) -> Result<usize> {
    let found = matches_under(proc_root, resolved, uid)?;
    stop_list(proc_root, &found)
}

fn stop_list(proc_root: &Path, found: &[ProcIdentity]) -> Result<usize> {
    let mut stopped = 0;
    for ident in found {
        if !signal_if_same(proc_root, ident, Signal::TERM)? {
            continue;
        }
        stopped += 1;
        if !wait_gone(proc_root, ident, TERM_WAIT)?
            && signal_if_same(proc_root, ident, Signal::KILL)?
        {
            let _ = wait_gone(proc_root, ident, KILL_WAIT)?;
        }
    }
    Ok(stopped)
}

fn wait_gone(proc_root: &Path, ident: &ProcIdentity, budget: Duration) -> Result<bool> {
    let deadline = Instant::now() + budget;
    loop {
        if !stamp_matches(proc_root, ident)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn start_normal(settings: &DriverSettings, busy: &dyn Fn() -> bool) -> Result<StartOutcome> {
    let home = home_dir()?;
    let runtime = crate::paths::runtime_dir()?;
    start_normal_at(
        settings,
        &home,
        host_arch(),
        Path::new(PROC_ROOT),
        &runtime,
        busy,
    )
}

pub fn start_normal_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
    busy: &dyn Fn() -> bool,
) -> Result<StartOutcome> {
    let _lock = acquire_lock_in(runtime)?;
    if busy() {
        return Err(Error::new("calibration is in progress"));
    }
    let resolved = locate(settings, home, arch)?;
    let found = matches_under(proc_root, &resolved, fsutil::current_uid())?;
    if found.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return Err(Error::new("calibration is in progress"));
    }
    if found.iter().any(|item| item.mode == DriverMode::Normal) {
        return Ok(StartOutcome::AlreadyRunning);
    }
    let spawned = spawn_driver(&resolved, DriverMode::Normal)?;
    Ok(StartOutcome::Started(spawned.child))
}

pub fn stop_driver(settings: &DriverSettings) -> Result<String> {
    let home = home_dir()?;
    let runtime = crate::paths::runtime_dir()?;
    stop_driver_at(settings, &home, host_arch(), Path::new(PROC_ROOT), &runtime)
}

pub fn stop_driver_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
) -> Result<String> {
    let _lock = acquire_lock_in(runtime)?;
    let resolved = locate(settings, home, arch)?;
    let _ = stop_matches(proc_root, &resolved, fsutil::current_uid())?;
    Ok("driver stopped".to_string())
}

/// Result of a recoil edit. `enabled` is the digit that was written.
#[derive(Debug)]
pub struct RecoilUpdate {
    pub enabled: bool,
    pub restarted: bool,
    pub child: Option<Child>,
}

struct RecoilWrite {
    key: &'static [u8],
    /// `None` flips the current digit. `Some` writes that digit.
    requested: Option<bool>,
}

pub fn recoil_message(enabled: bool, restarted: bool) -> String {
    let state = if enabled { "on" } else { "off" };
    if restarted {
        format!("{state}\ndriver restarted")
    } else {
        state.to_string()
    }
}

/// Read player 1 `EnableRecoil`. Errors when the driver or config is unusable.
pub fn read_recoil(settings: &DriverSettings) -> Result<bool> {
    let home = home_dir()?;
    let resolved = locate(settings, &home, host_arch())?;
    read_recoil_required(&resolved)
}

/// Read player 2 `EnableRecoilP2`. Errors when the driver or config is unusable,
/// or when that key is absent.
pub fn read_recoil_p2(settings: &DriverSettings) -> Result<bool> {
    let home = home_dir()?;
    let resolved = locate(settings, &home, host_arch())?;
    read_recoil_key(&resolved, ENABLE_RECOIL_P2)
}

/// Set player 1 `EnableRecoil` to `1` or `0`.
///
/// The caller does not hold the driver lock; this function takes it. A normal
/// driver that is already running is stopped and started again. A stopped
/// driver stays stopped. Calibration is left untouched.
pub fn set_recoil(
    settings: &DriverSettings,
    enabled: bool,
    busy: &dyn Fn() -> bool,
) -> Result<RecoilUpdate> {
    let home = home_dir()?;
    let runtime = crate::paths::runtime_dir()?;
    set_recoil_at(
        settings,
        &home,
        host_arch(),
        Path::new(PROC_ROOT),
        &runtime,
        enabled,
        busy,
    )
}

pub fn set_recoil_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
    enabled: bool,
    busy: &dyn Fn() -> bool,
) -> Result<RecoilUpdate> {
    set_recoil_key_at(
        settings,
        home,
        arch,
        proc_root,
        runtime,
        RecoilWrite {
            key: ENABLE_RECOIL,
            requested: Some(enabled),
        },
        busy,
    )
}

/// Set player 2 `EnableRecoilP2` to `1` or `0`, or flip it.
///
/// `enabled` of `None` reads the current digit under the driver lock and
/// writes the opposite. The caller does not hold the lock; this function
/// takes it. A normal driver that is already running is stopped and started
/// again. A stopped driver stays stopped. Calibration is left untouched.
/// `EnableRecoil` and every other key stay as they are.
pub fn set_recoil_p2(
    settings: &DriverSettings,
    enabled: Option<bool>,
    busy: &dyn Fn() -> bool,
) -> Result<RecoilUpdate> {
    let home = home_dir()?;
    let runtime = crate::paths::runtime_dir()?;
    set_recoil_p2_at(
        settings,
        &home,
        host_arch(),
        Path::new(PROC_ROOT),
        &runtime,
        enabled,
        busy,
    )
}

pub fn set_recoil_p2_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
    enabled: Option<bool>,
    busy: &dyn Fn() -> bool,
) -> Result<RecoilUpdate> {
    set_recoil_key_at(
        settings,
        home,
        arch,
        proc_root,
        runtime,
        RecoilWrite {
            key: ENABLE_RECOIL_P2,
            requested: enabled,
        },
        busy,
    )
}

fn set_recoil_key_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
    edit: RecoilWrite,
    busy: &dyn Fn() -> bool,
) -> Result<RecoilUpdate> {
    let _lock = acquire_lock_in(runtime)?;
    if busy() {
        return Err(Error::new("calibration is in progress"));
    }
    let resolved = locate(settings, home, arch)?;
    let found = matches_under(proc_root, &resolved, fsutil::current_uid())?;
    if found.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return Err(Error::new("calibration is in progress"));
    }
    let running: Vec<_> = found
        .into_iter()
        .filter(|item| item.mode == DriverMode::Normal)
        .collect();
    // Toggle reads the live digit only after the lock is held, then the same
    // writer publishes that one byte.
    let enabled = match edit.requested {
        Some(value) => value,
        None => !read_recoil_key(&resolved, edit.key)?,
    };
    write_recoil_key(&resolved, edit.key, enabled)?;
    if running.is_empty() {
        return Ok(RecoilUpdate {
            enabled,
            restarted: false,
            child: None,
        });
    }
    stop_list(proc_root, &running)?;
    if busy() {
        return Err(Error::new(
            "recoil was updated, but calibration is in progress",
        ));
    }
    let again = matches_under(proc_root, &resolved, fsutil::current_uid())?;
    if again.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return Err(Error::new(
            "recoil was updated, but calibration is in progress",
        ));
    }
    if again.iter().any(|item| item.mode == DriverMode::Normal) {
        return Err(Error::new(
            "recoil was updated, but the lightgun driver is still running",
        ));
    }
    let spawned = spawn_driver(&resolved, DriverMode::Normal).map_err(|err| {
        Error::new(format!(
            "recoil was updated, but the driver did not restart: {err}"
        ))
    })?;
    Ok(RecoilUpdate {
        enabled,
        restarted: true,
        child: Some(spawned.child),
    })
}

fn read_recoil_optional(resolved: &ResolvedDriver) -> Option<bool> {
    read_recoil_key(resolved, ENABLE_RECOIL).ok()
}

fn read_recoil_p2_optional(resolved: &ResolvedDriver) -> Option<bool> {
    read_recoil_key(resolved, ENABLE_RECOIL_P2).ok()
}

fn read_recoil_required(resolved: &ResolvedDriver) -> Result<bool> {
    read_recoil_key(resolved, ENABLE_RECOIL)
}

fn read_recoil_key(resolved: &ResolvedDriver, key: &[u8]) -> Result<bool> {
    let config = open_config(resolved)?;
    recoil_value(&config.bytes, key)
}

/// Caller holds the driver lock.
fn write_recoil_key(resolved: &ResolvedDriver, key: &[u8], enabled: bool) -> Result<()> {
    let dir = open_driver_dir(resolved)?;
    let current = read_config_at(&dir)?;
    let next = rewrite_recoil_key(&current.bytes, key, enabled)?;
    if next == current.bytes {
        return Ok(());
    }
    publish_config(&dir, &current, &next)
}

struct ConfigFile {
    bytes: Vec<u8>,
    dev: u64,
    ino: u64,
    mode: u32,
}

fn open_config(resolved: &ResolvedDriver) -> Result<ConfigFile> {
    let dir = open_driver_dir(resolved)?;
    read_config_at(&dir)
}

fn open_driver_dir(resolved: &ResolvedDriver) -> Result<OwnedFd> {
    let fd = rustix::fs::open(
        &resolved.dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Error::new(format!("{}: {err}", resolved.dir.display())))?;
    let stat = fsutil::fstat_fd(&fd)?;
    if !FileType::from_raw_mode(stat.st_mode).is_dir()
        || stat.st_dev != resolved.dir_dev
        || stat.st_ino != resolved.dir_ino
    {
        return Err(Error::new(format!(
            "{} is not the resolved driver folder",
            resolved.dir.display()
        )));
    }
    Ok(fd)
}

fn read_config_at(dir: &OwnedFd) -> Result<ConfigFile> {
    match rustix::fs::statat(dir, CONFIG_NAME, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => {
            let kind = FileType::from_raw_mode(stat.st_mode);
            if kind.is_symlink() {
                return Err(Error::new(format!("{CONFIG_NAME} is a symlink")));
            }
            if !kind.is_file() {
                return Err(Error::new(format!("{CONFIG_NAME} is not a regular file")));
            }
            if stat.st_size < 0 || stat.st_size as u64 > MAX_DRIVER_CONFIG {
                return Err(Error::new(format!(
                    "{CONFIG_NAME} is {} bytes; the limit is {MAX_DRIVER_CONFIG}",
                    stat.st_size.max(0)
                )));
            }
        }
        Err(rustix::io::Errno::NOENT) => {
            return Err(Error::new(format!(
                "{CONFIG_NAME} was not found in the driver folder"
            )));
        }
        Err(err) => return Err(Error::new(format!("{CONFIG_NAME}: {err}"))),
    }
    let fd = rustix::fs::openat(
        dir,
        CONFIG_NAME,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(config_open_error)?;
    let stat = fsutil::fstat_fd(&fd)?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return Err(Error::new(format!("{CONFIG_NAME} is not a regular file")));
    }
    if stat.st_size < 0 || stat.st_size as u64 > MAX_DRIVER_CONFIG {
        return Err(Error::new(format!(
            "{CONFIG_NAME} exceeds the {MAX_DRIVER_CONFIG} byte read limit"
        )));
    }
    let mut file = File::from(fd);
    let bytes = read_capped(&mut file, MAX_DRIVER_CONFIG)?;
    Ok(ConfigFile {
        bytes,
        dev: stat.st_dev,
        ino: stat.st_ino,
        mode: fsutil::mode_bits(stat.st_mode),
    })
}

fn config_open_error(err: rustix::io::Errno) -> Error {
    if err == rustix::io::Errno::LOOP {
        Error::new(format!("{CONFIG_NAME} is a symlink"))
    } else if err == rustix::io::Errno::NOENT {
        Error::new(format!("{CONFIG_NAME} was not found in the driver folder"))
    } else {
        Error::new(format!("{CONFIG_NAME}: {err}"))
    }
}

fn read_capped(file: &mut File, max_bytes: u64) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 8192];
    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > limit {
            return Err(Error::new(format!(
                "{CONFIG_NAME} exceeds the {max_bytes} byte read limit"
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

struct Staged<'a> {
    dir: &'a OwnedFd,
    name: String,
    dev: u64,
    ino: u64,
    armed: bool,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = unlink_if_same(self.dir, &self.name, self.dev, self.ino);
        }
    }
}

/// Publish `next` by renaming a temp file onto `LightgunMono.exe.config`.
///
/// `renameat` keeps the name present. The destination is checked again
/// immediately before that rename and is never a symlink. Only the new temp
/// inode is `fchmod`'d, to the mode the config already had.
fn publish_config(dir: &OwnedFd, current: &ConfigFile, next: &[u8]) -> Result<()> {
    let name = recoil_temp_name();
    let fd = fsutil::with_private_umask(|| {
        rustix::fs::openat(
            dir,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
    })
    .map_err(|err| Error::new(format!("temp file: {err}")))?;
    let stat = match fsutil::fstat_fd(&fd) {
        Ok(stat) => stat,
        Err(err) => {
            drop(fd);
            let _ = rustix::fs::unlinkat(dir, name.as_str(), AtFlags::empty());
            return Err(err);
        }
    };
    let mut staged = Staged {
        dir,
        name,
        dev: stat.st_dev,
        ino: stat.st_ino,
        armed: true,
    };
    if !FileType::from_raw_mode(stat.st_mode).is_file()
        || stat.st_nlink != 1
        || fsutil::mode_bits(stat.st_mode) != 0o600
    {
        return Err(Error::new(
            "refusing to write a recoil temp that is not a private regular file",
        ));
    }
    let mode = if current.mode == 0 {
        0o600
    } else {
        current.mode
    };
    if mode != 0o600 {
        rustix::fs::fchmod(&fd, Mode::from_bits_truncate(mode))
            .map_err(|err| Error::new(format!("temp file: {err}")))?;
        let again = fsutil::fstat_fd(&fd)?;
        if fsutil::mode_bits(again.st_mode) != mode {
            return Err(Error::new(
                "recoil temp file did not keep the config file mode",
            ));
        }
    }
    {
        let mut file = File::from(fd);
        file.write_all(next)?;
        file.sync_all()?;
    }
    let again = read_config_at(dir)?;
    if again.bytes != current.bytes || again.dev != current.dev || again.ino != current.ino {
        return Err(Error::new(
            "LightgunMono.exe.config changed while updating recoil; left it unchanged",
        ));
    }
    let listed = rustix::fs::statat(dir, CONFIG_NAME, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|err| Error::new(format!("{CONFIG_NAME}: {err}")))?;
    if !FileType::from_raw_mode(listed.st_mode).is_file()
        || listed.st_dev != current.dev
        || listed.st_ino != current.ino
    {
        return Err(Error::new(
            "LightgunMono.exe.config changed while updating recoil; left it unchanged",
        ));
    }
    rustix::fs::renameat(dir, staged.name.as_str(), dir, CONFIG_NAME)
        .map_err(|err| Error::new(format!("{CONFIG_NAME}: {err}")))?;
    staged.armed = false;
    let saved = read_config_at(dir)?;
    if saved.bytes != next
        || saved.dev != staged.dev
        || saved.ino != staged.ino
        || saved.mode != mode
    {
        return Err(Error::new(format!("{CONFIG_NAME} was not saved")));
    }
    Ok(())
}

fn recoil_temp_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|stamp| stamp.as_nanos())
        .unwrap_or(0);
    format!(".aimborder-recoil-{}-{nanos}.tmp", std::process::id())
}

fn unlink_if_same(dir: &OwnedFd, name: &str, dev: u64, ino: u64) -> Result<()> {
    let stat = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(err) => return Err(Error::new(format!("temp file: {err}"))),
    };
    let kind = FileType::from_raw_mode(stat.st_mode);
    if kind.is_symlink() || !kind.is_file() || stat.st_dev != dev || stat.st_ino != ino {
        return Ok(());
    }
    rustix::fs::unlinkat(dir, name, AtFlags::empty())
        .map_err(|err| Error::new(format!("temp file: {err}")))
}

enum RecoilClass {
    Digit { at: usize, enabled: bool },
    Bad,
    Missing,
}

fn recoil_value(bytes: &[u8], key: &[u8]) -> Result<bool> {
    match classify_recoil_key(bytes, key) {
        RecoilClass::Digit { enabled, .. } => Ok(enabled),
        RecoilClass::Bad => Err(recoil_key_problem(key, false)),
        RecoilClass::Missing => Err(recoil_key_problem(key, true)),
    }
}

fn rewrite_recoil_key(bytes: &[u8], key: &[u8], enabled: bool) -> Result<Vec<u8>> {
    match classify_recoil_key(bytes, key) {
        RecoilClass::Digit { at, .. } => {
            let mut out = bytes.to_vec();
            out[at] = if enabled { b'1' } else { b'0' };
            Ok(out)
        }
        RecoilClass::Bad => Err(recoil_key_problem(key, false)),
        RecoilClass::Missing => Err(recoil_key_problem(key, true)),
    }
}

fn recoil_key_problem(key: &[u8], missing: bool) -> Error {
    let name = std::str::from_utf8(key).unwrap_or("recoil key");
    if missing {
        Error::new(format!("{name} was not found in {CONFIG_NAME}"))
    } else {
        Error::new(format!("{name} must be 0 or 1 in {CONFIG_NAME}"))
    }
}

fn classify_recoil_key(bytes: &[u8], key: &[u8]) -> RecoilClass {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            match find_bytes(&bytes[i + 4..], b"-->") {
                Some(rel) => i += 4 + rel + 3,
                None => break,
            }
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let next = bytes.get(i + 1).copied();
        if matches!(next, Some(b'/') | Some(b'!') | Some(b'?')) {
            i = skip_markup(bytes, i);
            continue;
        }
        let (next_i, hit) = inspect_add(bytes, i, key);
        if let Some(class) = hit {
            return class;
        }
        i = if next_i > i { next_i } else { i + 1 };
    }
    RecoilClass::Missing
}

fn inspect_add(bytes: &[u8], start: usize, key: &[u8]) -> (usize, Option<RecoilClass>) {
    let mut i = start + 1;
    let Some((name, next)) = take_name(bytes, i) else {
        return (skip_markup(bytes, start), None);
    };
    i = next;
    if name != b"add" {
        return (skip_markup(bytes, start), None);
    }
    let mut key_match = false;
    let mut saw_key = false;
    let mut digit: Option<(usize, bool)> = None;
    let mut saw_value = false;
    loop {
        i = skip_space(bytes, i);
        if i >= bytes.len() {
            return (bytes.len(), None);
        }
        match bytes[i] {
            b'>' => {
                i += 1;
                break;
            }
            b'/' => {
                let after = skip_space(bytes, i + 1);
                if bytes.get(after) == Some(&b'>') {
                    i = after + 1;
                    break;
                }
                return (skip_markup(bytes, start), None);
            }
            _ => {
                let Some((attr, next)) = take_name(bytes, i) else {
                    return (skip_markup(bytes, start), None);
                };
                i = skip_space(bytes, next);
                if bytes.get(i) != Some(&b'=') {
                    return (skip_markup(bytes, start), None);
                }
                i = skip_space(bytes, i + 1);
                let Some(quote) = bytes
                    .get(i)
                    .copied()
                    .filter(|byte| *byte == b'"' || *byte == b'\'')
                else {
                    return (skip_markup(bytes, start), None);
                };
                i += 1;
                let value_at = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    return (bytes.len(), None);
                }
                let value = &bytes[value_at..i];
                i += 1;
                if attr == b"key" && !saw_key {
                    saw_key = true;
                    key_match = value == key;
                } else if attr == b"value" && !saw_value {
                    saw_value = true;
                    if value.len() == 1 && matches!(value[0], b'0' | b'1') {
                        digit = Some((value_at, value[0] == b'1'));
                    }
                }
            }
        }
    }
    if !key_match {
        return (i, None);
    }
    match digit {
        Some((at, enabled)) => (i, Some(RecoilClass::Digit { at, enabled })),
        None => (i, Some(RecoilClass::Bad)),
    }
}

fn take_name(bytes: &[u8], start: usize) -> Option<(&[u8], usize)> {
    let mut i = start;
    while i < bytes.len() && is_name_byte(bytes[i]) {
        i += 1;
    }
    (i > start).then_some((&bytes[start..i], i))
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-' | b'.')
}

fn skip_space(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn skip_markup(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    let mut quote = 0_u8;
    while i < bytes.len() {
        let byte = bytes[i];
        if quote != 0 {
            if byte == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = byte;
            i += 1;
            continue;
        }
        if byte == b'>' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len())
        .position(|window| window == needle)
}

pub fn plan_calibration(settings: &DriverSettings) -> Result<Plan> {
    let home = home_dir()?;
    let runtime = crate::paths::runtime_dir()?;
    plan_calibration_at(settings, &home, host_arch(), Path::new(PROC_ROOT), &runtime)
}

pub fn plan_calibration_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
) -> Result<Plan> {
    let _lock = acquire_lock_in(runtime)?;
    let resolved = locate(settings, home, arch)?;
    let found = matches_under(proc_root, &resolved, fsutil::current_uid())?;
    if found.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return Err(Error::new("calibration is already running"));
    }
    Ok(Plan {
        restart_normal: found.iter().any(|item| item.mode == DriverMode::Normal),
    })
}

pub fn launch_calibration(
    settings: &DriverSettings,
    preparing: &dyn Fn() -> bool,
) -> Result<Option<Spawned>> {
    let home = home_dir()?;
    let runtime = crate::paths::runtime_dir()?;
    launch_calibration_at(
        settings,
        &home,
        host_arch(),
        Path::new(PROC_ROOT),
        &runtime,
        preparing,
    )
}

pub fn launch_calibration_at(
    settings: &DriverSettings,
    home: &Path,
    arch: HostArch,
    proc_root: &Path,
    runtime: &Path,
    preparing: &dyn Fn() -> bool,
) -> Result<Option<Spawned>> {
    let _lock = acquire_lock_in(runtime)?;
    if !preparing() {
        return Ok(None);
    }
    let resolved = locate(settings, home, arch)?;
    let found = matches_under(proc_root, &resolved, fsutil::current_uid())?;
    if found.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return Err(Error::new("calibration is already running"));
    }
    let normals: Vec<_> = found
        .into_iter()
        .filter(|item| item.mode == DriverMode::Normal)
        .collect();
    stop_list(proc_root, &normals)?;
    if !preparing() {
        return Ok(None);
    }
    let again = matches_under(proc_root, &resolved, fsutil::current_uid())?;
    if again.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return Err(Error::new("calibration is already running"));
    }
    if again.iter().any(|item| item.mode == DriverMode::Normal) {
        return Err(Error::new("lightgun driver is still running"));
    }
    Ok(Some(spawn_driver(&resolved, DriverMode::Calibrate)?))
}

pub fn stop_spawned(spawned: &Spawned) {
    let _ = signal_if_same(Path::new(PROC_ROOT), &spawned.identity, Signal::TERM);
    let _ = wait_gone(Path::new(PROC_ROOT), &spawned.identity, TERM_WAIT);
    let _ = signal_if_same(Path::new(PROC_ROOT), &spawned.identity, Signal::KILL);
}

fn home_dir() -> Result<PathBuf> {
    let value = std::env::var("HOME").map_err(|_| Error::new("HOME is not set"))?;
    if value.is_empty() || value.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(Error::new("HOME is not set"));
    }
    Ok(PathBuf::from(value))
}

fn plain(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        out.push(ch);
        if out.chars().count() >= MESSAGE_CHARS {
            break;
        }
    }
    out
}

impl Supervisor {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SupervisorInner {
                phase: Phase::Idle,
                restart_normal: false,
                cancel_restart: false,
                started: Instant::now(),
                ident: None,
                children: Vec::new(),
                last_error: String::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SupervisorInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn is_busy(&self) -> bool {
        !matches!(self.lock().phase, Phase::Idle)
    }

    pub fn is_preparing(&self) -> bool {
        matches!(self.lock().phase, Phase::Preparing)
    }

    pub fn begin(&self, restart_normal: bool) -> Result<()> {
        let mut guard = self.lock();
        if !matches!(guard.phase, Phase::Idle) {
            return Err(Error::new("calibration is already running"));
        }
        guard.phase = Phase::Preparing;
        guard.restart_normal = restart_normal;
        guard.cancel_restart = false;
        guard.started = Instant::now();
        guard.ident = None;
        Ok(())
    }

    /// Leave Preparing or Live. `true` means the normal driver should return.
    pub fn abort(&self) -> bool {
        let mut guard = self.lock();
        let restart =
            guard.restart_normal && !guard.cancel_restart && !matches!(guard.phase, Phase::Idle);
        guard.phase = Phase::Idle;
        guard.ident = None;
        guard.cancel_restart = true;
        restart
    }

    pub fn cancel(&self) -> bool {
        let mut guard = self.lock();
        let was_busy = !matches!(guard.phase, Phase::Idle);
        guard.cancel_restart = true;
        guard.phase = Phase::Idle;
        guard.ident = None;
        was_busy
    }

    pub fn mark_live(&self, child: Child, identity: ProcIdentity) -> bool {
        let mut guard = self.lock();
        if !matches!(guard.phase, Phase::Preparing) {
            drop(guard);
            kill_child(child);
            return false;
        }
        guard.ident = Some(identity);
        guard.children.push(child);
        guard.phase = Phase::Live;
        guard.started = Instant::now();
        true
    }

    pub fn track(&self, child: Child) {
        let mut guard = self.lock();
        guard.children.push(child);
        reap(&mut guard.children);
    }

    pub fn set_error(&self, message: impl Into<String>) {
        self.lock().last_error = plain(&message.into());
    }

    pub fn reap_children(&self) {
        let mut guard = self.lock();
        reap(&mut guard.children);
    }

    pub fn note_running(&self) {
        let mut guard = self.lock();
        if matches!(guard.phase, Phase::Idle) {
            guard.last_error.clear();
        }
    }

    pub fn last_error(&self) -> String {
        self.lock().last_error.clone()
    }

    pub fn poll(&self) -> Poll {
        let mut guard = self.lock();
        reap(&mut guard.children);
        match guard.phase {
            Phase::Idle => Poll::Idle,
            Phase::Preparing => {
                if guard.started.elapsed() > PREPARE_LIMIT {
                    let restart = guard.restart_normal && !guard.cancel_restart;
                    guard.phase = Phase::Idle;
                    guard.last_error = plain("calibration did not start");
                    Poll::Ended { restart }
                } else {
                    Poll::Pending
                }
            }
            Phase::Live => {
                let alive = guard
                    .ident
                    .as_ref()
                    .and_then(|ident| stamp_matches(Path::new(PROC_ROOT), ident).ok())
                    .unwrap_or(false);
                if alive {
                    Poll::Pending
                } else {
                    let restart = guard.restart_normal && !guard.cancel_restart;
                    guard.phase = Phase::Idle;
                    guard.ident = None;
                    Poll::Ended { restart }
                }
            }
        }
    }

    /// Stop supervising calibration because the daemon is exiting.
    ///
    /// Returns whether the normal driver was running before calibration and
    /// should be started again. A normal driver that is already running is
    /// left alone when this returns `None`.
    pub fn take_shutdown_restart(&self) -> Option<bool> {
        let mut guard = self.lock();
        if matches!(guard.phase, Phase::Idle) {
            return None;
        }
        let restart = guard.restart_normal && !guard.cancel_restart;
        guard.cancel_restart = true;
        guard.phase = Phase::Idle;
        guard.ident = None;
        Some(restart)
    }
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

fn reap(children: &mut Vec<Child>) {
    children.retain_mut(|child| match child.try_wait() {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(_) => false,
    });
}

fn kill_child(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    fn touch_exe(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        let exe = dir.join(EXE_NAME);
        fs::write(&exe, b"not a real driver").unwrap();
        let _ = fs::set_permissions(&exe, fs::Permissions::from_mode(0o644));
    }

    fn stat_line(start: u64) -> String {
        format!("1 (mono proc) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {start}")
    }

    #[test]
    fn starttime_ignores_spaces_inside_comm() {
        let text = "42 (my proc) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 99999";
        assert_eq!(parse_starttime(text), Some(99999));
    }

    #[test]
    fn classify_accepts_known_forms_only() {
        let normal = |args: &[&str]| {
            classify_strings(&args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>())
        };
        assert_eq!(
            normal(&["mono", "LightgunMono.exe"]),
            Some(DriverMode::Normal)
        );
        assert_eq!(
            normal(&["./mono", "./LightgunMono.exe"]),
            Some(DriverMode::Normal)
        );
        assert_eq!(
            normal(&[
                "/usr/bin/mono-sgen",
                "/opt/Lightgun/LightgunMono.exe",
                "joystick"
            ]),
            Some(DriverMode::Normal)
        );
        assert_eq!(
            normal(&["mono-service", "LightgunMono.exe", "joystick"]),
            Some(DriverMode::Normal)
        );
        assert_eq!(
            normal(&["mono", "LightgunMono.exe", "sdl"]),
            Some(DriverMode::Calibrate)
        );
        assert_eq!(
            normal(&["mono", "LightgunMono.exe", "sdl", "30"]),
            Some(DriverMode::Calibrate)
        );
        assert_eq!(
            normal(&["mono", "LightgunMono.exe", "steam", "joystick", "sdl"]),
            Some(DriverMode::Calibrate)
        );
        assert_eq!(normal(&["mono"]), None);
        assert_eq!(normal(&["mono", "30"]), None);
        assert_eq!(normal(&["mono", "LightgunMono.exe", "30"]), None);
        assert_eq!(normal(&["mono", "NotLightgunMono.exe"]), None);
        assert_eq!(normal(&["notmono", "LightgunMono.exe"]), None);
        assert_eq!(normal(&["mono", "LightgunMono.exe", "extra"]), None);
        assert_eq!(normal(&["mono", "../LightgunMono.exe"]), None);
    }

    #[test]
    fn discovery_prefers_standard_and_skips_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let games = tmp.path().join("Games");
        let release = games.join("SindenLightgunSoftwareReleaseV2.08b");
        let soft = release.join("SindenLightgunLinuxSoftwareV2.05");
        touch_exe(&soft.join("PCversion/Standard/Lightgun"));
        touch_exe(&soft.join("PCversion/Ubuntu_Version22_04_Beta/LightgunUbuntu_22_04"));
        touch_exe(&soft.join("SteamdeckVersion/Lightgun"));
        touch_exe(&release.join("Pedal/UpdateExistingLinuxBuilds"));
        let linked = soft.join("PCversion/Standard/Linked");
        touch_exe(&tmp.path().join("elsewhere"));
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), &linked).unwrap();

        let found = discover_in(&games, HostArch::X86_64).unwrap();
        assert!(found.dir.ends_with("PCversion/Standard/Lightgun"));

        let arm = discover_in(&games, HostArch::Aarch64).unwrap();
        assert!(arm.dir.ends_with("PCversion/Standard/Lightgun"));
    }

    #[test]
    fn discovery_skips_a_symlinked_preferred_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let games = tmp.path().join("Games");
        let soft = games
            .join("SindenLightgunRelease")
            .join("SindenLightgunLinux");
        let real = tmp.path().join("outside");
        touch_exe(&real);
        let standard = soft.join("PCversion/Standard/Lightgun");
        fs::create_dir_all(standard.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &standard).unwrap();
        touch_exe(&soft.join("PCversion/Ubuntu_Version22_04_Beta/LightgunUbuntu_22_04"));
        let found = discover_in(&games, HostArch::X86_64).unwrap();
        assert!(found
            .dir
            .ends_with("Ubuntu_Version22_04_Beta/LightgunUbuntu_22_04"));
    }

    #[test]
    fn two_releases_are_an_error_and_games_symlink_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let games = tmp.path().join("Games");
        touch_exe(
            &games
                .join("SindenLightgunA")
                .join("SindenLightgunSoft")
                .join("PCversion/Standard/Lightgun"),
        );
        touch_exe(&games.join("SindenLightgunB").join("Lightgun"));
        let err = discover_in(&games, HostArch::X86_64).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("SindenLightgunA"), "{text}");
        assert!(text.contains("SindenLightgunB"), "{text}");

        let link = tmp.path().join("linked-games");
        std::os::unix::fs::symlink(&games, &link).unwrap();
        let err = discover_in(&link, HostArch::X86_64).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
    }

    #[test]
    fn configured_path_does_not_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let games_home = tmp.path();
        touch_exe(&games_home.join("Games/SindenLightgunBox/SindenLightgunSoft/Lightgun"));
        let settings = DriverSettings {
            path: Some("/no/such/lightgun".into()),
            autostart: false,
        };
        let err = locate(&settings, games_home, HostArch::X86_64).unwrap_err();
        assert!(err.to_string().contains("configured driver path"), "{err}");
        let unset = DriverSettings::default();
        let found = locate(&unset, games_home, HostArch::X86_64).unwrap();
        assert!(found.dir.ends_with("Lightgun"));
    }

    #[test]
    fn tilde_and_relative_paths() {
        let home = Path::new("/home/player");
        let expanded = expand_driver_path("~/Games/Lightgun", home).unwrap();
        assert_eq!(expanded, PathBuf::from("/home/player/Games/Lightgun"));
        assert!(expand_driver_path("~other/Lightgun", home).is_err());
        assert!(expand_driver_path("Games/Lightgun", home).is_err());
    }

    #[test]
    fn validate_rejects_symlink_dir_and_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        touch_exe(&real);
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(validate_dir(&link).is_err());
        let exe = real.join(EXE_NAME);
        fs::remove_file(&exe).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("nope"), &exe).unwrap();
        assert!(validate_dir(&real).is_err());
    }

    fn write_fake_proc(root: &Path, pid: &str, cmdline: &[u8], cwd: &Path, uid: u32, start: u64) {
        write_fake_proc_state(root, pid, cmdline, cwd, uid, start, 'S');
    }

    fn write_fake_proc_state(
        root: &Path,
        pid: &str,
        cmdline: &[u8],
        cwd: &Path,
        uid: u32,
        start: u64,
        state: char,
    ) {
        let dir = root.join(pid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cmdline"), cmdline).unwrap();
        let stat = stat_line(start).replacen(" S ", &format!(" {state} "), 1);
        fs::write(dir.join("stat"), stat).unwrap();
        fs::write(
            dir.join("status"),
            format!("Name:\tfake\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        )
        .unwrap();
        std::os::unix::fs::symlink(cwd, dir.join("cwd")).unwrap();
    }

    #[test]
    fn matches_exact_argv_cwd_and_uid() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = tmp.path().join("Lightgun");
        touch_exe(&driver);
        let resolved = validate_dir(&driver).unwrap();
        let proc_root = tmp.path().join("proc");
        fs::create_dir(&proc_root).unwrap();
        let uid = fsutil::current_uid();
        write_fake_proc(
            &proc_root,
            "10",
            b"mono\0LightgunMono.exe\0",
            &driver,
            uid,
            10,
        );
        write_fake_proc(
            &proc_root,
            "11",
            b"mono-service\0LightgunMono.exe\0joystick\0",
            &driver,
            uid,
            11,
        );
        write_fake_proc(&proc_root, "12", b"mono\x0030\0", &driver, uid, 12);
        write_fake_proc(
            &proc_root,
            "13",
            b"mono\0LightgunMono.exe\0",
            &driver,
            uid.wrapping_add(1),
            13,
        );
        let elsewhere = tmp.path().join("else");
        touch_exe(&elsewhere);
        write_fake_proc(
            &proc_root,
            "14",
            b"mono\0LightgunMono.exe\0",
            &elsewhere,
            uid,
            14,
        );
        write_fake_proc(
            &proc_root,
            "15",
            b"mono\0LightgunMono.exe\0sdl\0",
            &driver,
            uid,
            15,
        );
        let found = matches_under(&proc_root, &resolved, uid).unwrap();
        let pids: Vec<_> = found.iter().map(|item| item.pid).collect();
        assert!(pids.contains(&10), "{pids:?}");
        assert!(pids.contains(&11), "{pids:?}");
        assert!(pids.contains(&15), "{pids:?}");
        assert!(!pids.contains(&12), "{pids:?}");
        assert!(!pids.contains(&13), "{pids:?}");
        assert!(!pids.contains(&14), "{pids:?}");
        assert_eq!(
            found.iter().find(|item| item.pid == 15).unwrap().mode,
            DriverMode::Calibrate
        );
        write_fake_proc_state(
            &proc_root,
            "16",
            b"mono\0LightgunMono.exe\0",
            &driver,
            uid,
            16,
            'Z',
        );
        let ident = ProcIdentity {
            pid: 16,
            starttime: 16,
            uid,
            mode: DriverMode::Normal,
        };
        assert!(!stamp_matches(&proc_root, &ident).unwrap());
        let again = matches_under(&proc_root, &resolved, uid).unwrap();
        assert!(!again.iter().any(|item| item.pid == 16), "{again:?}");
    }

    #[test]
    fn duplicate_scan_does_not_spawn() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = tmp.path().join("Lightgun");
        touch_exe(&driver);
        let home = tmp.path().join("home");
        fs::create_dir(&home).unwrap();
        let proc_root = tmp.path().join("proc");
        fs::create_dir(&proc_root).unwrap();
        let runtime = tmp.path().join("run");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let uid = fsutil::current_uid();
        write_fake_proc(
            &proc_root,
            "40",
            b"mono\0./LightgunMono.exe\0steam\0",
            &driver,
            uid,
            40,
        );
        let settings = DriverSettings {
            path: Some(driver.to_str().unwrap().to_string()),
            autostart: false,
        };
        let outcome = start_normal_at(
            &settings,
            &home,
            HostArch::X86_64,
            &proc_root,
            &runtime,
            &|| false,
        )
        .unwrap();
        assert!(matches!(outcome, StartOutcome::AlreadyRunning));
    }

    #[test]
    fn lock_rejects_loose_mode_symlink_and_hard_link() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let lock = runtime.join(LOCK_NAME);
        fs::write(&lock, b"x").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(acquire_lock_in(&runtime).is_err());
        let mode = fs::symlink_metadata(&lock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);

        fs::remove_file(&lock).unwrap();
        fs::write(&lock, b"x").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&lock, tmp.path().join("extra")).unwrap();
        assert!(acquire_lock_in(&runtime).is_err());
        assert!(lock.exists());

        fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("nope"), &lock).unwrap();
        assert!(acquire_lock_in(&runtime).is_err());
        assert!(fs::symlink_metadata(&lock)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn second_process_hears_the_lock_is_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let held = open_lock(&runtime).unwrap();
        let err = open_lock(&runtime).unwrap_err();
        assert!(err.to_string().contains("in progress"), "{err}");
        drop(held);
        let again = open_lock(&runtime).unwrap();
        drop(again);
    }

    struct Reap(Option<Child>);

    impl Drop for Reap {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn sleeper(dir: &Path) -> PathBuf {
        let src = dir.join("sleeper.rs");
        fs::write(
            &src,
            "fn main(){std::thread::sleep(std::time::Duration::from_secs(30));}\n",
        )
        .unwrap();
        let bin = dir.join("sleeper");
        let status = Command::new("rustc")
            .arg("--edition=2021")
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .status()
            .expect("rustc");
        assert!(status.success());
        bin
    }

    #[test]
    fn detached_spawn_uses_a_new_process_group() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = sleeper(tmp.path());
        let child = spawn_detached(&bin, &[], tmp.path()).unwrap();
        let reap = Reap(Some(child));
        let child = reap.0.as_ref().unwrap();
        let pid = Pid::from_raw(child.id() as i32).unwrap();
        let group = rustix::process::getpgid(Some(pid)).unwrap();
        let ours = rustix::process::getpgrp();
        assert_ne!(group, ours);
        let sid = rustix::process::getsid(Some(pid)).unwrap();
        assert_eq!(sid, pid);
        assert_ne!(sid, rustix::process::getsid(None).unwrap());
    }

    fn write_ids(dir: &Path, vendor: &str, product: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("idVendor"), vendor).unwrap();
        fs::write(dir.join("idProduct"), product).unwrap();
    }

    #[test]
    fn sinden_tty_matches_ids_uevent_and_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let class = tmp.path().join("class/tty");
        write_ids(&class.join("ttyACM2/device"), "16c0\n", "0f38\n");
        write_ids(&class.join("ttyACM0/device"), "16c0\n", "9999\n");
        write_ids(&class.join("ttyUSB0/device"), "16c0\n", "0f38\n");

        let uevent = class.join("ttyACM4/device");
        fs::create_dir_all(&uevent).unwrap();
        fs::write(
            uevent.join("uevent"),
            "DEVTYPE=usb_interface\nPRODUCT=16c0/f38/101\n",
        )
        .unwrap();

        let usb = tmp.path().join("devices/1-2");
        write_ids(&usb, "16C0\n", "0F38\n");
        let iface = usb.join("1-2:1.0");
        fs::create_dir_all(&iface).unwrap();
        let linked = class.join("ttyACM1");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&iface, linked.join("device")).unwrap();

        assert_eq!(
            find_sinden_ttys(&class),
            ["ttyACM1", "ttyACM2", "ttyACM4"].map(str::to_string)
        );
        assert!(resolve_sinden_port(&class, &tmp.path().join("dev")).is_none());
    }

    #[test]
    fn sinden_tty_ignores_non_matching_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let class = tmp.path().join("class/tty");
        fs::create_dir_all(&class).unwrap();
        assert!(find_sinden_ttys(&class).is_empty());
        write_ids(&class.join("ttyACM0/device"), "16c0\n", "9999\n");
        write_ids(&class.join("ttyACM3/device"), "1234\n", "0f38\n");
        fs::create_dir_all(class.join("ttyACM9/device")).unwrap();
        assert!(find_sinden_ttys(&class).is_empty());
    }

    #[test]
    fn sinden_tty_matches_every_sinden_product_from_ids_and_uevent() {
        let tmp = tempfile::tempdir().unwrap();
        let class = tmp.path().join("class/tty");
        let products = ["0f38", "0f39", "0f01", "0f02"];
        for (index, product) in products.iter().enumerate() {
            write_ids(
                &class.join(format!("ttyACM{index}/device")),
                "16c0\n",
                &format!("{product}\n"),
            );
            let uevent = class.join(format!("ttyACM{}/device", index + 4));
            fs::create_dir_all(&uevent).unwrap();
            fs::write(
                uevent.join("uevent"),
                format!("DEVTYPE=usb_interface\nPRODUCT=16c0/{product}/100\n"),
            )
            .unwrap();
        }
        write_ids(&class.join("ttyACM8/device"), "16c0\n", "9999\n");
        write_ids(&class.join("ttyACM9/device"), "1234\n", "0f38\n");
        let bad_product = class.join("ttyACM10/device");
        fs::create_dir_all(&bad_product).unwrap();
        fs::write(
            bad_product.join("uevent"),
            "DEVTYPE=usb_interface\nPRODUCT=16c0/9999/100\n",
        )
        .unwrap();
        let bad_vendor = class.join("ttyACM11/device");
        fs::create_dir_all(&bad_vendor).unwrap();
        fs::write(
            bad_vendor.join("uevent"),
            "DEVTYPE=usb_interface\nPRODUCT=1234/0f39/100\n",
        )
        .unwrap();

        assert_eq!(
            find_sinden_ttys(&class),
            (0..8)
                .map(|index| format!("ttyACM{index}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn sinden_tty_follows_real_sysfs_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = tmp.path().join("sys");
        let class = sys.join("class/tty");
        fs::create_dir_all(&class).unwrap();

        let iface = sys.join("devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2.2/1-2.2:1.0");
        let tty_dir = iface.join("tty/ttyACM0");
        fs::create_dir_all(&tty_dir).unwrap();
        fs::write(
            iface.join("uevent"),
            "DEVTYPE=usb_interface\nPRODUCT=16c0/f38/100\n",
        )
        .unwrap();
        write_ids(iface.parent().unwrap(), "16c0\n", "0f38\n");
        std::os::unix::fs::symlink("../../../1-2.2:1.0", tty_dir.join("device")).unwrap();
        std::os::unix::fs::symlink(
            "../../devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2.2/1-2.2:1.0/tty/ttyACM0",
            class.join("ttyACM0"),
        )
        .unwrap();

        let device = device_dir(&class.join("ttyACM0"), &sys).unwrap();
        assert_eq!(device, fs::canonicalize(&iface).unwrap());
        assert!(device.starts_with(fs::canonicalize(&sys).unwrap()));

        let names = find_sinden_ttys(&class);
        assert_eq!(
            names
                .first()
                .map(|name| Path::new("/dev").join(name))
                .as_deref(),
            Some(Path::new("/dev/ttyACM0"))
        );

        let outside = tmp.path().join("outside");
        write_ids(&outside, "16c0\n", "0f38\n");
        let escaped = class.join("ttyACM1");
        fs::create_dir_all(&escaped).unwrap();
        std::os::unix::fs::symlink(&outside, escaped.join("device")).unwrap();
        assert_eq!(find_sinden_ttys(&class), ["ttyACM0".to_string()]);
    }

    #[test]
    fn sinden_port_rejects_symlink_and_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let class = tmp.path().join("class/tty");
        write_ids(&class.join("ttyACM0/device"), "16c0\n", "0f38\n");
        let dev = tmp.path().join("dev");
        fs::create_dir(&dev).unwrap();
        let outside = dev.join("outside");
        fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, dev.join("ttyACM0")).unwrap();
        assert!(resolve_sinden_port(&class, &dev).is_none());
        assert_eq!(fs::read(&outside).unwrap(), b"keep");

        fs::remove_file(dev.join("ttyACM0")).unwrap();
        fs::write(dev.join("ttyACM0"), b"not a device").unwrap();
        assert!(resolve_sinden_port(&class, &dev).is_none());
    }

    #[test]
    fn driver_log_rotates_and_refuses_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        let log = dir.join("driver.log");
        let previous = dir.join("driver.log.1");

        fs::create_dir(&dir).unwrap();
        let mut created = fs::File::create(&log).unwrap();
        created.write_all(b"old-log").unwrap();
        created.set_len(DRIVER_LOG_MAX + 8).unwrap();
        drop(created);
        let opened = open_driver_log_in(&dir).unwrap();
        drop(opened);
        let rotated = fs::read(&previous).unwrap();
        assert!(rotated.starts_with(b"old-log"), "{rotated:?}");
        assert!(rotated.len() > DRIVER_LOG_MAX as usize);
        let meta = fs::metadata(&log).unwrap();
        assert!(meta.len() <= DRIVER_LOG_MAX);
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert!(!previous.is_symlink());

        fs::write(&log, b"hello").unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
        let mut again = open_driver_log_in(&dir).unwrap();
        again.write_all(b"!").unwrap();
        drop(again);
        assert_eq!(fs::read(&log).unwrap(), b"hello!");

        let outside = tmp.path().join("outside");
        fs::write(&outside, b"keep").unwrap();
        fs::remove_file(&log).unwrap();
        std::os::unix::fs::symlink(&outside, &log).unwrap();
        assert!(open_driver_log_in(&dir).is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
        assert!(fs::symlink_metadata(&log).unwrap().file_type().is_symlink());

        fs::remove_file(&log).unwrap();
        let mut big = fs::File::create(&log).unwrap();
        big.write_all(b"live").unwrap();
        big.set_len(DRIVER_LOG_MAX + 4).unwrap();
        drop(big);
        fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&previous).unwrap();
        std::os::unix::fs::symlink(&outside, &previous).unwrap();
        let truncated = open_driver_log_in(&dir).unwrap();
        drop(truncated);
        assert!(fs::symlink_metadata(&previous)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
        assert!(fs::metadata(&log).unwrap().len() <= DRIVER_LOG_MAX);

        let link_dir = tmp.path().join("linkdir");
        std::os::unix::fs::symlink(&dir, &link_dir).unwrap();
        assert!(open_driver_log_in(&link_dir).is_err());
    }

    #[test]
    fn detached_spawn_appends_to_the_driver_log() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        fs::create_dir(&dir).unwrap();
        let log = open_driver_log_in(&dir).unwrap();
        let mut child = spawn_process(
            Path::new("/bin/echo"),
            &["logged-line"],
            tmp.path(),
            None,
            Some(log),
        )
        .unwrap();
        let status = child.wait().unwrap();
        assert!(status.success());
        let text = fs::read_to_string(dir.join("driver.log")).unwrap();
        assert!(text.contains("logged-line"), "{text}");
    }

    #[test]
    fn stop_kills_only_the_matching_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = tmp.path().join("Lightgun");
        touch_exe(&driver);
        let resolved = validate_dir(&driver).unwrap();
        let bin = sleeper(tmp.path());
        let match_child = Command::new(&bin)
            .arg0("mono")
            .arg("LightgunMono.exe")
            .current_dir(&driver)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let decoy = Command::new(&bin)
            .arg0("mono")
            .arg("30")
            .current_dir(&driver)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut match_reap = Reap(Some(match_child));
        let mut decoy_reap = Reap(Some(decoy));
        let match_pid = match_reap.0.as_ref().unwrap().id();
        let decoy_pid = decoy_reap.0.as_ref().unwrap().id();
        let stamp = read_stamp(Path::new(PROC_ROOT), match_pid as i32)
            .unwrap()
            .unwrap();
        let wrong = ProcIdentity {
            pid: match_pid as i32,
            starttime: stamp.0.wrapping_add(5),
            uid: stamp.1,
            mode: DriverMode::Normal,
        };
        assert!(!signal_if_same(Path::new(PROC_ROOT), &wrong, Signal::TERM).unwrap());
        assert!(stamp_matches(
            Path::new(PROC_ROOT),
            &ProcIdentity {
                pid: match_pid as i32,
                starttime: stamp.0,
                uid: stamp.1,
                mode: DriverMode::Normal,
            }
        )
        .unwrap());
        let found = matches_under(Path::new(PROC_ROOT), &resolved, fsutil::current_uid()).unwrap();
        assert!(
            found.iter().any(|item| item.pid == match_pid as i32),
            "{found:?}"
        );
        let stopped = stop_matches(Path::new(PROC_ROOT), &resolved, fsutil::current_uid()).unwrap();
        assert!(stopped >= 1, "stopped {stopped} found {found:?}");
        assert!(
            !matches_under(Path::new(PROC_ROOT), &resolved, fsutil::current_uid())
                .unwrap()
                .iter()
                .any(|item| item.pid == match_pid as i32),
            "a dead driver still counts as running"
        );
        let status = match_reap.0.as_mut().unwrap().try_wait().unwrap();
        assert!(status.is_some(), "matching driver is still running");
        let decoy_status = decoy_reap.0.as_mut().unwrap().try_wait().unwrap();
        assert!(decoy_status.is_none(), "decoy {decoy_pid} was stopped");
        match_reap.0.take();
    }

    #[test]
    fn supervisor_ends_calibration_and_remembers_restart() {
        let sup = Supervisor::new();
        sup.begin(true).unwrap();
        assert!(sup.is_busy());
        let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        let stamp = read_stamp(Path::new(PROC_ROOT), pid).unwrap().unwrap();
        let ident = ProcIdentity {
            pid,
            starttime: stamp.0,
            uid: stamp.1,
            mode: DriverMode::Calibrate,
        };
        assert!(sup.mark_live(child, ident));
        assert_eq!(sup.poll(), Poll::Pending);
        let again = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        assert!(!sup.mark_live(
            again,
            ProcIdentity {
                pid: 1,
                starttime: 1,
                uid: 1,
                mode: DriverMode::Calibrate,
            }
        ));
        sup.cancel();
        assert_eq!(sup.poll(), Poll::Idle);
        let _ = signal_if_same(
            Path::new(PROC_ROOT),
            &ProcIdentity {
                pid,
                starttime: stamp.0,
                uid: stamp.1,
                mode: DriverMode::Calibrate,
            },
            Signal::KILL,
        );
    }

    #[test]
    fn prepare_timeout_ends_the_hold() {
        let sup = Supervisor::new();
        sup.begin(true).unwrap();
        sup.lock().started = Instant::now() - Duration::from_secs(10);
        assert_eq!(sup.poll(), Poll::Ended { restart: true });
        assert!(!sup.is_busy());
    }

    struct RecoilSetup {
        _tmp: tempfile::TempDir,
        driver: PathBuf,
        home: PathBuf,
        proc_root: PathBuf,
        runtime: PathBuf,
    }

    impl RecoilSetup {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let driver = tmp.path().join("Lightgun");
            touch_exe(&driver);
            let home = tmp.path().join("home");
            fs::create_dir(&home).unwrap();
            let proc_root = tmp.path().join("proc");
            fs::create_dir(&proc_root).unwrap();
            let runtime = tmp.path().join("run");
            fs::create_dir(&runtime).unwrap();
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
            Self {
                _tmp: tmp,
                driver,
                home,
                proc_root,
                runtime,
            }
        }

        fn settings(&self) -> DriverSettings {
            DriverSettings {
                path: Some(self.driver.to_str().unwrap().to_string()),
                autostart: false,
            }
        }

        fn config_path(&self) -> PathBuf {
            self.driver.join(CONFIG_NAME)
        }

        fn query(&self) -> DriverStatus {
            query_at(
                &self.settings(),
                &self.home,
                HostArch::X86_64,
                &self.proc_root,
                false,
                "",
            )
        }

        fn set(&self, enabled: bool) -> Result<RecoilUpdate> {
            set_recoil_at(
                &self.settings(),
                &self.home,
                HostArch::X86_64,
                &self.proc_root,
                &self.runtime,
                enabled,
                &|| false,
            )
        }

        fn set_p2(&self, enabled: Option<bool>) -> Result<RecoilUpdate> {
            set_recoil_p2_at(
                &self.settings(),
                &self.home,
                HostArch::X86_64,
                &self.proc_root,
                &self.runtime,
                enabled,
                &|| false,
            )
        }
    }

    fn sample_config(p1: char) -> Vec<u8> {
        sample_config_players(p1, '0')
    }

    fn sample_config_players(p1: char, p2: char) -> Vec<u8> {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        let text = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
             <configuration>\r\n\
             \t<appSettings>\r\n\
             \t\t<!-- <add key=\"EnableRecoil\" value=\"0\" /> -->\r\n\
             \t\t<!-- <add key=\"EnableRecoilP2\" value=\"1\" /> -->\r\n\
             \t\t<add key=\"EnableRecoil\" value=\"{p1}\" />\r\n\
             \t\t<add key=\"EnableRecoilP2\" value=\"{p2}\" />\r\n\
             \t\t<add key=\"IAgreeRecoilTermsInLicense\" value=\"1\" />\r\n\
             \t\t<add key=\"RecoilTrigger\" value=\"1\" />\r\n\
             \t\t<add key=\"RecoilStrength\" value=\"5\" />\r\n\
             \t</appSettings>\r\n\
             </configuration>\r\n"
        );
        bytes.extend(text.into_bytes());
        bytes
    }

    fn digit_diffs(before: &[u8], after: &[u8]) -> Vec<(usize, u8, u8)> {
        before
            .iter()
            .zip(after.iter())
            .enumerate()
            .filter_map(|(index, (left, right))| (left != right).then_some((index, *left, *right)))
            .collect()
    }

    #[test]
    fn reads_enable_recoil_as_bool_or_none() {
        assert_eq!(
            recoil_value(br#"<add key="EnableRecoil" value="1" />"#, ENABLE_RECOIL).ok(),
            Some(true)
        );
        assert_eq!(
            recoil_value(br#"<add key="EnableRecoil" value="0" />"#, ENABLE_RECOIL).ok(),
            Some(false)
        );
        assert_eq!(
            recoil_value(br#"<add key="Other" value="1" />"#, ENABLE_RECOIL).ok(),
            None
        );
        assert_eq!(
            recoil_value(br#"<add key="EnableRecoilP2" value="1" />"#, ENABLE_RECOIL).ok(),
            None
        );

        let setup = RecoilSetup::new();
        assert_eq!(setup.query().recoil, None);
        fs::write(setup.config_path(), sample_config('1')).unwrap();
        assert_eq!(setup.query().recoil, Some(true));
        fs::write(setup.config_path(), sample_config('0')).unwrap();
        assert_eq!(setup.query().recoil, Some(false));
        fs::write(setup.config_path(), b"<add key=\"Other\" value=\"1\" />").unwrap();
        assert_eq!(setup.query().recoil, None);
        fs::remove_file(setup.config_path()).unwrap();
        assert_eq!(setup.query().recoil, None);
    }

    #[test]
    fn recoil_edit_changes_only_the_p1_digit() {
        let setup = RecoilSetup::new();
        let original = sample_config('0');
        let path = setup.config_path();
        fs::write(&path, &original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let updated = setup.set(true).unwrap();
        assert!(!updated.restarted);
        assert!(updated.child.is_none());
        let turned_on = fs::read(&path).unwrap();
        let diffs = digit_diffs(&original, &turned_on);
        assert_eq!(diffs.len(), 1, "{diffs:?}");
        assert_eq!(diffs[0].1, b'0');
        assert_eq!(diffs[0].2, b'1');
        let text = String::from_utf8(turned_on.clone()).unwrap();
        assert!(text.contains("<!-- <add key=\"EnableRecoil\" value=\"0\" /> -->"));
        assert!(text.contains("key=\"EnableRecoil\" value=\"1\""));
        assert!(text.contains("EnableRecoilP2\" value=\"0\""));
        assert!(text.contains("IAgreeRecoilTermsInLicense\" value=\"1\""));
        assert!(text.contains("RecoilTrigger\" value=\"1\""));
        assert!(text.contains("RecoilStrength\" value=\"5\""));
        assert!(turned_on.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert!(turned_on.windows(2).any(|pair| pair == b"\r\n"));
        assert_eq!(
            fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );

        setup.set(false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        for entry in fs::read_dir(&setup.driver).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().starts_with(".aimborder-recoil-"),
                "{}",
                name.to_string_lossy()
            );
        }
    }

    #[test]
    fn rewrite_recoil_keeps_quote_style_and_attribute_order() {
        let swapped = rewrite_recoil_key(
            br#"<add value="0" key="EnableRecoil"/>"#,
            ENABLE_RECOIL,
            true,
        )
        .unwrap();
        assert_eq!(swapped, br#"<add value="1" key="EnableRecoil"/>"#);
        let quoted = rewrite_recoil_key(
            br#"<add key='EnableRecoil' value='1'/>"#,
            ENABLE_RECOIL,
            false,
        )
        .unwrap();
        assert_eq!(quoted, br#"<add key='EnableRecoil' value='0'/>"#);
        let err = rewrite_recoil_key(
            br#"<add key="EnableRecoil" value="true"/>"#,
            ENABLE_RECOIL,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("0 or 1"), "{err}");
        let err = rewrite_recoil_key(
            br#"<add key="EnableRecoilP2" value="1"/>"#,
            ENABLE_RECOIL,
            true,
        )
        .unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
    }

    #[test]
    fn recoil_write_refuses_symlink_and_unsafe_files() {
        let setup = RecoilSetup::new();
        let original = sample_config('0');
        let outside = setup._tmp.path().join("outside.config");
        fs::write(&outside, &original).unwrap();
        std::os::unix::fs::symlink(&outside, setup.config_path()).unwrap();
        let err = setup.set(true).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(fs::read(&outside).unwrap(), original);
        assert!(fs::symlink_metadata(setup.config_path())
            .unwrap()
            .file_type()
            .is_symlink());

        fs::remove_file(setup.config_path()).unwrap();
        fs::create_dir(setup.config_path()).unwrap();
        let err = setup.set(true).unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err}");
        assert!(fs::metadata(setup.config_path()).unwrap().is_dir());

        fs::remove_dir(setup.config_path()).unwrap();
        let mut file = fs::File::create(setup.config_path()).unwrap();
        file.write_all(b"keep").unwrap();
        file.set_len(MAX_DRIVER_CONFIG + 1).unwrap();
        drop(file);
        let err = setup.set(true).unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
        assert_eq!(
            fs::metadata(setup.config_path()).unwrap().len(),
            MAX_DRIVER_CONFIG + 1
        );
        let mut head = [0_u8; 4];
        fs::File::open(setup.config_path())
            .unwrap()
            .read_exact(&mut head)
            .unwrap();
        assert_eq!(&head, b"keep");
    }

    #[test]
    fn recoil_edit_leaves_calibration_and_a_bad_value_alone() {
        let setup = RecoilSetup::new();
        let original = sample_config('0');
        fs::write(setup.config_path(), &original).unwrap();
        write_fake_proc(
            &setup.proc_root,
            "15",
            b"mono\0LightgunMono.exe\0sdl\0",
            &setup.driver,
            fsutil::current_uid(),
            15,
        );
        let err = setup.set(true).unwrap_err();
        assert!(err.to_string().contains("calibration"), "{err}");
        assert_eq!(fs::read(setup.config_path()).unwrap(), original);

        fs::remove_dir_all(setup.proc_root.join("15")).unwrap();
        fs::write(
            setup.config_path(),
            b"<add key=\"EnableRecoil\" value=\"true\" />",
        )
        .unwrap();
        let err = setup.set(false).unwrap_err();
        assert!(err.to_string().contains("0 or 1"), "{err}");
        assert_eq!(
            fs::read(setup.config_path()).unwrap(),
            b"<add key=\"EnableRecoil\" value=\"true\" />"
        );
    }

    #[test]
    fn driver_status_json_serializes_recoil() {
        for (recoil, expected) in [
            (Some(true), serde_json::Value::Bool(true)),
            (Some(false), serde_json::Value::Bool(false)),
            (None, serde_json::Value::Null),
        ] {
            let status = DriverStatus {
                state: "stopped".into(),
                autostart: false,
                message: String::new(),
                recoil,
                recoil_p2: None,
            };
            let value = serde_json::to_value(&status).unwrap();
            assert_eq!(value["recoil"], expected);
            assert_eq!(value["recoil_p2"], serde_json::Value::Null);
            let back: DriverStatus = serde_json::from_value(value).unwrap();
            assert_eq!(back, status);
        }
        let old = serde_json::json!({
            "state": "running",
            "autostart": true,
            "message": ""
        });
        let back: DriverStatus = serde_json::from_value(old).unwrap();
        assert_eq!(back.recoil, None);
        assert_eq!(back.recoil_p2, None);
    }

    #[test]
    fn reads_enable_recoil_p2_without_changing_player_1() {
        assert_eq!(
            recoil_value(
                br#"<add key="EnableRecoilP2" value="1" />"#,
                ENABLE_RECOIL_P2
            )
            .ok(),
            Some(true)
        );
        assert_eq!(
            recoil_value(
                br#"<add key="EnableRecoilP2" value="0" />"#,
                ENABLE_RECOIL_P2
            )
            .ok(),
            Some(false)
        );
        assert_eq!(
            recoil_value(br#"<add key="EnableRecoil" value="1" />"#, ENABLE_RECOIL_P2).ok(),
            None
        );
        let commented = b"<!-- <add key=\"EnableRecoilP2\" value=\"1\" /> -->\n\
                          <add key=\"EnableRecoil\" value=\"0\" />\n\
                          <add key=\"EnableRecoilP2\" value=\"0\" />";
        assert_eq!(recoil_value(commented, ENABLE_RECOIL_P2).ok(), Some(false));
        assert_eq!(recoil_value(commented, ENABLE_RECOIL).ok(), Some(false));

        let setup = RecoilSetup::new();
        assert_eq!(setup.query().recoil_p2, None);
        fs::write(setup.config_path(), sample_config_players('1', '0')).unwrap();
        assert_eq!(setup.query().recoil, Some(true));
        assert_eq!(setup.query().recoil_p2, Some(false));
        fs::write(setup.config_path(), sample_config_players('0', '1')).unwrap();
        assert_eq!(setup.query().recoil, Some(false));
        assert_eq!(setup.query().recoil_p2, Some(true));
        fs::write(
            setup.config_path(),
            br#"<add key="EnableRecoil" value="1" />"#,
        )
        .unwrap();
        assert_eq!(setup.query().recoil, Some(true));
        assert_eq!(setup.query().recoil_p2, None);
        fs::write(setup.config_path(), b"not xml").unwrap();
        assert_eq!(setup.query().recoil, None);
        assert_eq!(setup.query().recoil_p2, None);
        fs::remove_file(setup.config_path()).unwrap();
        assert_eq!(setup.query().recoil_p2, None);
    }

    #[test]
    fn recoil_p2_edit_changes_only_the_p2_digit() {
        let setup = RecoilSetup::new();
        let original = sample_config_players('1', '0');
        let path = setup.config_path();
        fs::write(&path, &original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let updated = setup.set_p2(Some(true)).unwrap();
        assert!(updated.enabled);
        assert!(!updated.restarted);
        let turned_on = fs::read(&path).unwrap();
        let diffs = digit_diffs(&original, &turned_on);
        assert_eq!(diffs.len(), 1, "{diffs:?}");
        assert_eq!(diffs[0].1, b'0');
        assert_eq!(diffs[0].2, b'1');
        let text = String::from_utf8(turned_on.clone()).unwrap();
        assert!(text.contains("<!-- <add key=\"EnableRecoilP2\" value=\"1\" /> -->"));
        assert!(text.contains("key=\"EnableRecoil\" value=\"1\""));
        assert!(text.contains("key=\"EnableRecoilP2\" value=\"1\""));
        assert!(text.contains("IAgreeRecoilTermsInLicense\" value=\"1\""));
        assert!(text.contains("RecoilTrigger\" value=\"1\""));
        assert!(text.contains("RecoilStrength\" value=\"5\""));
        assert_eq!(
            fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );

        let toggled = setup.set_p2(None).unwrap();
        assert!(!toggled.enabled);
        assert_eq!(fs::read(&path).unwrap(), original);

        let quoted = rewrite_recoil_key(
            br#"<add value="0" key="EnableRecoilP2"/>"#,
            ENABLE_RECOIL_P2,
            true,
        )
        .unwrap();
        assert_eq!(quoted, br#"<add value="1" key="EnableRecoilP2"/>"#);
        let both = br#"<add key="EnableRecoil" value="0"/><add key="EnableRecoilP2" value="0"/>"#;
        let only_p2 = rewrite_recoil_key(both, ENABLE_RECOIL_P2, true).unwrap();
        assert_eq!(
            only_p2,
            br#"<add key="EnableRecoil" value="0"/><add key="EnableRecoilP2" value="1"/>"#
        );
        let err = rewrite_recoil_key(
            br#"<add key="EnableRecoil" value="1"/>"#,
            ENABLE_RECOIL_P2,
            true,
        )
        .unwrap_err();
        assert!(err.to_string().contains("EnableRecoilP2"), "{err}");
        assert!(err.to_string().contains("not found"), "{err}");

        for entry in fs::read_dir(&setup.driver).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().starts_with(".aimborder-recoil-"),
                "{}",
                name.to_string_lossy()
            );
        }
    }

    #[test]
    fn recoil_p2_missing_or_bad_value_is_left_alone() {
        let setup = RecoilSetup::new();
        let original = b"<add key=\"EnableRecoil\" value=\"1\" />".to_vec();
        fs::write(setup.config_path(), &original).unwrap();
        let err = setup.set_p2(Some(true)).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        assert_eq!(fs::read(setup.config_path()).unwrap(), original);
        let err = setup.set_p2(None).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        assert_eq!(fs::read(setup.config_path()).unwrap(), original);

        let bad = b"<add key=\"EnableRecoil\" value=\"0\" /><add key=\"EnableRecoilP2\" value=\"true\" />";
        fs::write(setup.config_path(), bad).unwrap();
        assert_eq!(setup.query().recoil, Some(false));
        assert_eq!(setup.query().recoil_p2, None);
        let err = setup.set_p2(Some(false)).unwrap_err();
        assert!(err.to_string().contains("0 or 1"), "{err}");
        assert_eq!(fs::read(setup.config_path()).unwrap(), bad);
    }

    #[test]
    fn recoil_p2_write_refuses_symlink() {
        let setup = RecoilSetup::new();
        let original = sample_config_players('1', '0');
        let outside = setup._tmp.path().join("outside.config");
        fs::write(&outside, &original).unwrap();
        std::os::unix::fs::symlink(&outside, setup.config_path()).unwrap();
        let err = setup.set_p2(Some(true)).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(fs::read(&outside).unwrap(), original);
        assert!(fs::symlink_metadata(setup.config_path())
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn driver_status_json_serializes_recoil_p2() {
        let status = DriverStatus {
            state: "running".into(),
            autostart: true,
            message: String::new(),
            recoil: Some(false),
            recoil_p2: Some(true),
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["recoil"], serde_json::Value::Bool(false));
        assert_eq!(value["recoil_p2"], serde_json::Value::Bool(true));
        assert!(value.get("recoil").is_some());
        let back: DriverStatus = serde_json::from_value(value).unwrap();
        assert_eq!(back, status);

        let legacy = serde_json::json!({
            "state": "stopped",
            "autostart": false,
            "message": "",
            "recoil": true
        });
        let back: DriverStatus = serde_json::from_value(legacy).unwrap();
        assert_eq!(back.recoil, Some(true));
        assert_eq!(back.recoil_p2, None);
    }
}
