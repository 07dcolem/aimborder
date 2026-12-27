//! Optional overlay markers from a companion, in global logical pixels.
//!
//! AimBorder does not know which panel drew them. A companion writes one
//! small file per monitor under `$XDG_RUNTIME_DIR/aimborder/markers/`. The
//! cursor is compared in the same coordinate space. With no files, or no
//! cursor, nothing is drawn and nothing is logged by this module.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::fsutil;

const MAX_MARKER_BYTES: u64 = 1024;
const MAX_MARKERS: usize = 16;
/// Logical pixels around the icon that still count as "near".
pub const PROXIMITY_PX: f64 = 64.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    pub monitor: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub fn markers_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("aimborder").join("markers")
}

pub fn publish(runtime_dir: &Path, marker: &Marker) -> Result<()> {
    validate_marker(marker)?;
    if !process_alive(marker.pid) {
        return Err(Error::new("marker pid is not running"));
    }
    let dir = prepare_dir(runtime_dir)?;
    let path = marker_path(&dir, &marker.monitor)?;
    let bytes = serde_json::to_vec(&json!({
        "v": 1,
        "monitor": marker.monitor,
        "x": marker.x,
        "y": marker.y,
        "w": marker.w,
        "h": marker.h,
        "pid": marker.pid,
    }))?;
    fsutil::write_private_file(&path, &bytes)
}

pub fn clear(runtime_dir: &Path, monitor: &str) -> Result<()> {
    validate_monitor(monitor)?;
    let path = marker_path(&markers_dir(runtime_dir), monitor)?;
    fsutil::remove_private_file(&path)
}

/// Markers whose writer is still alive. A dead pid is removed.
/// A bad file is skipped and left in place.
pub fn load(runtime_dir: &Path) -> Vec<Marker> {
    let dir = markers_dir(runtime_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut markers = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        match read_marker(&path) {
            Ok(marker) if process_alive(marker.pid) => markers.push(marker),
            Ok(marker) => {
                if let Ok(name) = marker_path(&dir, &marker.monitor) {
                    if name == path {
                        let _ = fsutil::remove_private_file(&path);
                    }
                }
            }
            Err(_) => {}
        }
        if markers.len() >= MAX_MARKERS {
            break;
        }
    }
    markers.sort_by(|left, right| left.monitor.cmp(&right.monitor));
    markers
}

pub fn hint_rects(
    markers: &[Marker],
    cursor: Option<(f64, f64)>,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
    buf_w: u32,
    buf_h: u32,
) -> Vec<PixelRect> {
    let Some((cursor_x, cursor_y)) = cursor else {
        return Vec::new();
    };
    if !cursor_x.is_finite() || !cursor_y.is_finite() || scale <= 0 {
        return Vec::new();
    }
    let mut rects = Vec::new();
    for marker in markers {
        if !near(marker, cursor_x, cursor_y) {
            continue;
        }
        let Some(rect) = to_buffer(marker, origin_x, origin_y, scale, buf_w, buf_h) else {
            continue;
        };
        rects.push(rect);
    }
    rects
}

fn near(marker: &Marker, cursor_x: f64, cursor_y: f64) -> bool {
    let left = f64::from(marker.x) - PROXIMITY_PX;
    let top = f64::from(marker.y) - PROXIMITY_PX;
    let right = f64::from(marker.x + marker.w) + PROXIMITY_PX;
    let bottom = f64::from(marker.y + marker.h) + PROXIMITY_PX;
    cursor_x >= left && cursor_x < right && cursor_y >= top && cursor_y < bottom
}

fn to_buffer(
    marker: &Marker,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
    buf_w: u32,
    buf_h: u32,
) -> Option<PixelRect> {
    let x = marker.x.checked_sub(origin_x)?.checked_mul(scale)?;
    let y = marker.y.checked_sub(origin_y)?.checked_mul(scale)?;
    let w = marker.w.checked_mul(scale)?;
    let h = marker.h.checked_mul(scale)?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let buf_w = i32::try_from(buf_w).ok()?;
    let buf_h = i32::try_from(buf_h).ok()?;
    if x >= buf_w || y >= buf_h || x + w <= 0 || y + h <= 0 {
        return None;
    }
    Some(PixelRect { x, y, w, h })
}

fn prepare_dir(runtime_dir: &Path) -> Result<PathBuf> {
    crate::paths::validate_runtime_dir(runtime_dir)?;
    let root = runtime_dir.join("aimborder");
    let dir = root.join("markers");
    fsutil::ensure_private_dir(&root)?;
    fsutil::ensure_private_dir(&dir)?;
    Ok(dir)
}

fn marker_path(dir: &Path, monitor: &str) -> Result<PathBuf> {
    validate_monitor(monitor)?;
    Ok(dir.join(format!("{monitor}.json")))
}

fn read_marker(path: &Path) -> Result<Marker> {
    let bytes = fsutil::read_limited(path, MAX_MARKER_BYTES)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    parse_marker(&value)
}

fn parse_marker(value: &Value) -> Result<Marker> {
    if value.get("v").and_then(Value::as_u64) != Some(1) {
        return Err(Error::new("marker has an unexpected version"));
    }
    let monitor = value.get("monitor").and_then(Value::as_str).unwrap_or("");
    validate_monitor(monitor)?;
    let marker = Marker {
        monitor: monitor.to_string(),
        x: coord(value.get("x"))?,
        y: coord(value.get("y"))?,
        w: extent(value.get("w"))?,
        h: extent(value.get("h"))?,
        pid: pid_field(value.get("pid"))?,
    };
    validate_marker(&marker)?;
    Ok(marker)
}

fn validate_marker(marker: &Marker) -> Result<()> {
    validate_monitor(&marker.monitor)?;
    if !(-100_000..=100_000).contains(&marker.x) || !(-100_000..=100_000).contains(&marker.y) {
        return Err(Error::new("marker position is out of range"));
    }
    if !(1..=512).contains(&marker.w) || !(1..=512).contains(&marker.h) {
        return Err(Error::new("marker size is out of range"));
    }
    if marker.pid <= 1 {
        return Err(Error::new("marker pid is not a user process"));
    }
    Ok(())
}

pub fn validate_monitor(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || name.starts_with('-')
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | ':'))
    {
        return Err(Error::new("monitor name is empty or unexpected"));
    }
    Ok(())
}

fn coord(value: Option<&Value>) -> Result<i32> {
    let Some(number) = value.and_then(Value::as_i64) else {
        return Err(Error::new("marker coordinate is not an integer"));
    };
    i32::try_from(number).map_err(|_| Error::new("marker coordinate is out of range"))
}

fn extent(value: Option<&Value>) -> Result<i32> {
    coord(value)
}

fn pid_field(value: Option<&Value>) -> Result<u32> {
    let Some(number) = value.and_then(Value::as_u64) else {
        return Err(Error::new("marker pid is not an integer"));
    };
    u32::try_from(number).map_err(|_| Error::new("marker pid is out of range"))
}

pub fn process_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    let path = PathBuf::from("/proc").join(pid.to_string());
    match fs::symlink_metadata(&path) {
        Ok(meta) => meta.is_dir() && !meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn sample(monitor: &str, x: i32, y: i32) -> Marker {
        Marker {
            monitor: monitor.into(),
            x,
            y,
            w: 36,
            h: 28,
            pid: std::process::id(),
        }
    }

    #[test]
    fn two_monitors_keep_separate_global_coordinates() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path();
        std::fs::create_dir(runtime).ok();
        std::fs::set_permissions(runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        publish(runtime, &sample("eDP-2", 1000, 6)).unwrap();
        publish(runtime, &sample("HDMI-A-1", 8, 1084)).unwrap();
        let loaded = load(runtime);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].monitor, "HDMI-A-1");
        assert_eq!((loaded[0].x, loaded[0].y), (8, 1084));
        assert_eq!(loaded[1].monitor, "eDP-2");
        assert_eq!((loaded[1].x, loaded[1].y), (1000, 6));
        let mode = std::fs::metadata(markers_dir(runtime).join("eDP-2.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        clear(runtime, "eDP-2").unwrap();
        let loaded = load(runtime);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].monitor, "HDMI-A-1");
    }

    #[test]
    fn bad_files_and_a_dead_pid_do_not_become_hints() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path();
        std::fs::set_permissions(runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        publish(runtime, &sample("eDP-2", 960, 0)).unwrap();
        let junk = markers_dir(runtime).join("bad.json");
        std::fs::write(&junk, b"{not json").unwrap();
        std::os::unix::fs::symlink(&junk, markers_dir(runtime).join("link.json")).unwrap();
        let dead = markers_dir(runtime).join("DP-1.json");
        std::fs::write(
            &dead,
            br#"{"v":1,"monitor":"DP-1","x":0,"y":0,"w":10,"h":10,"pid":4294967294}"#,
        )
        .unwrap();
        let loaded = load(runtime);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].monitor, "eDP-2");
        assert!(!dead.exists());
        assert!(junk.exists());

        assert!(publish(
            runtime,
            &Marker {
                monitor: "../x".into(),
                x: 0,
                y: 0,
                w: 10,
                h: 10,
                pid: std::process::id(),
            }
        )
        .is_err());
        assert!(parse_marker(&serde_json::json!({
            "v": 1, "monitor": "eDP-2", "x": 1.5, "y": 0, "w": 10, "h": 10, "pid": 10
        }))
        .is_err());
    }

    #[test]
    fn marker_positions_allow_negatives_inside_the_existing_range() {
        validate_marker(&sample("DP-1", -100, -20)).unwrap();
        validate_marker(&sample("DP-1", -100_000, -100_000)).unwrap();
        validate_marker(&sample("DP-1", 100_000, 100_000)).unwrap();
        assert!(validate_marker(&sample("DP-1", -100_001, 0)).is_err());
        assert!(validate_marker(&sample("DP-1", 0, 100_001)).is_err());
    }

    #[test]
    fn hint_follows_the_cursor_and_the_monitor_scale() {
        let marker = sample("eDP-2", 1000, 4);
        let near_cursor = hint_rects(
            std::slice::from_ref(&marker),
            Some((1010.0, 10.0)),
            960,
            0,
            2,
            3840,
            2160,
        );
        assert_eq!(
            near_cursor,
            vec![PixelRect {
                x: 80,
                y: 8,
                w: 72,
                h: 56
            }]
        );
        assert!(hint_rects(
            std::slice::from_ref(&marker),
            Some((2000.0, 10.0)),
            960,
            0,
            2,
            3840,
            2160
        )
        .is_empty());
        assert!(hint_rects(std::slice::from_ref(&marker), None, 960, 0, 2, 3840, 2160).is_empty());
        let other = hint_rects(&[marker], Some((1010.0, 10.0)), 0, 1080, 1, 1920, 1080);
        assert!(other.is_empty());
    }
}
