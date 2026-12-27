//! `/proc` scan used for process rules and non-Hyprland compositors.

use std::fs;
use std::path::Path;

use crate::error::{Error, Result};
use crate::fsutil;
use crate::limits::{MAX_PROC_CMDLINE, MAX_PROC_COMM, MAX_PROC_PIDS};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub comm: String,
    pub cmdline: String,
}

pub fn scan_processes() -> Result<Vec<ProcessInfo>> {
    let entries = fs::read_dir("/proc").map_err(|err| Error::new(format!("read /proc: {err}")))?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| Error::new(format!("read /proc: {err}")))?;
        if found.len() >= MAX_PROC_PIDS {
            break;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Some(info) = lookup_dir(pid, &entry.path()) else {
            continue;
        };
        found.push(info);
    }
    Ok(found)
}

/// `comm` and `cmdline` for one pid. Missing, empty, and unreadable are `None`.
pub fn lookup(pid: u32) -> Option<ProcessInfo> {
    lookup_dir(pid, &Path::new("/proc").join(pid.to_string()))
}

fn lookup_dir(pid: u32, dir: &Path) -> Option<ProcessInfo> {
    if pid == 0 {
        return None;
    }
    let comm = read_proc_text(&dir.join("comm"), MAX_PROC_COMM as u64)?;
    let cmdline = read_proc_text(&dir.join("cmdline"), MAX_PROC_CMDLINE as u64)
        .unwrap_or_default()
        .replace('\0', " ")
        .trim()
        .to_string();
    let comm = comm.trim_end_matches('\n').trim().to_string();
    if comm.is_empty() && cmdline.is_empty() {
        return None;
    }
    Some(ProcessInfo { pid, comm, cmdline })
}

fn read_proc_text(path: &Path, max_bytes: u64) -> Option<String> {
    let bytes = fsutil::read_limited(path, max_bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_this_process() {
        let procs = scan_processes().unwrap();
        let me = procs
            .iter()
            .find(|proc| proc.pid == std::process::id())
            .expect("this process is visible in /proc");
        assert!(!me.comm.is_empty() || !me.cmdline.is_empty());
        let looked = lookup(std::process::id()).expect("lookup sees this process");
        assert_eq!(looked.pid, me.pid);
        assert_eq!(looked.comm, me.comm);
        assert!(lookup(0).is_none());
    }
}
