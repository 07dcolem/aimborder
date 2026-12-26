//! Lightgun driver discovery and process control.
//!
//! The configured value is a folder. The interpreter is always `/usr/bin/mono`,
//! the program name is always `LightgunMono.exe`, and the arguments are a
//! fixed set. Nothing in here shells out or uses `sudo`.
//!
//! A driver started by AimBorder uses its own process group and null stdio, so
//! a short CLI (and the plugin's `timeout` wrapper) can exit without killing
//! it or filling a pipe. The process is not tied to the daemon: after a daemon
//! restart it is found again by argv, cwd, uid, and start time.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FileType, Mode, OFlags};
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

/// Cross-process lock for driver start, stop, and calibration.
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
        return status("unavailable", settings.autostart, "HOME is not set");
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
    if calibrating {
        let message = if last_error.is_empty() {
            "Calibration is running. Hold the lightgun's D-pad left, then move the cursor to the bottom right."
        } else {
            last_error
        };
        return status("calibrating", autostart, message);
    }
    let resolved = match locate(settings, home, arch) {
        Ok(resolved) => resolved,
        Err(err) => return status("unavailable", autostart, &public_locate_message(&err)),
    };
    match matches_under(proc_root, &resolved, fsutil::current_uid()) {
        Ok(found) => describe_found(&found, autostart, last_error),
        Err(err) => status(
            "unavailable",
            autostart,
            &format!("could not check the lightgun driver: {err}"),
        ),
    }
}

fn describe_found(found: &[ProcIdentity], autostart: bool, last_error: &str) -> DriverStatus {
    if found.iter().any(|item| item.mode == DriverMode::Calibrate) {
        return status(
            "calibrating",
            autostart,
            "Calibration is running. Hold the lightgun's D-pad left, then move the cursor to the bottom right.",
        );
    }
    if found.iter().any(|item| item.mode == DriverMode::Normal) {
        return status("running", autostart, "");
    }
    if let Err(err) = mono_ready() {
        return status("unavailable", autostart, &err.to_string());
    }
    status("stopped", autostart, last_error)
}

fn public_locate_message(err: &Error) -> String {
    let text = err.to_string();
    if text.contains("no lightgun driver found") {
        "No lightgun driver found. Set path under [driver] to the folder that contains LightgunMono.exe.".to_string()
    } else {
        text
    }
}

fn status(state: &str, autostart: bool, message: &str) -> DriverStatus {
    DriverStatus {
        state: state.to_string(),
        autostart,
        message: plain(message),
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
    if !program.is_absolute() {
        return Err(Error::new("driver program path must be absolute"));
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map_err(|err| Error::new(format!("start lightgun driver: {err}")))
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
    let mut child = spawn_detached(Path::new(MONO), &args, &resolved.dir)?;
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
        let home = Path::new("/home/dylan");
        let expanded = expand_driver_path("~/Games/Lightgun", home).unwrap();
        assert_eq!(expanded, PathBuf::from("/home/dylan/Games/Lightgun"));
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
}
