//! Hyprland IPC. Commands go to `.socket.sock`; events come from `.socket2.sock`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::limits::MAX_HYPR_RESPONSE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyprClient {
    pub address: String,
    pub class: String,
    pub title: String,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HyprEvent {
    OpenWindow {
        address: String,
        class: String,
        title: String,
    },
    CloseWindow {
        address: String,
    },
    Title {
        address: String,
        title: String,
    },
    FocusedMonitor {
        name: String,
    },
    /// The focused window changed. The payload is not trusted; callers refetch.
    ActiveWindow,
    /// Runtime config was reloaded, which drops keyword changes made over IPC.
    ConfigReloaded,
}

/// One mapped-or-not toplevel from `j/clients`, with the fields fullscreen needs.
#[derive(Debug, Clone, PartialEq)]
pub struct HyprWindow {
    pub address: String,
    pub class: String,
    pub title: String,
    /// Owning process, when Hyprland reported one. Used only to read that pid.
    pub pid: Option<u32>,
    pub xwayland: bool,
    pub fullscreen: i64,
    pub tags: Vec<String>,
    pub mapped: bool,
    pub hidden: bool,
    pub monitor_id: i64,
    pub at_x: i32,
    pub at_y: i32,
    pub size_w: i32,
    pub size_h: i32,
    pub focus_history: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HyprMonitor {
    pub id: i64,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

pub fn instance_signature() -> Option<String> {
    let value = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    validate_signature(&value).ok()?;
    Some(value)
}

pub fn validate_signature(signature: &str) -> Result<()> {
    if signature.is_empty()
        || signature.len() > 128
        || !signature
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(Error::new(
            "HYPRLAND_INSTANCE_SIGNATURE is empty or contains an unexpected character",
        ));
    }
    Ok(())
}

pub fn socket_path(runtime_dir: &Path, signature: &str, name: &str) -> Result<PathBuf> {
    validate_signature(signature)?;
    if name.contains('/') || name.contains('\0') {
        return Err(Error::new("invalid hyprland socket name"));
    }
    Ok(runtime_dir.join("hypr").join(signature).join(name))
}

pub fn command_socket(runtime_dir: &Path, signature: &str) -> Result<PathBuf> {
    socket_path(runtime_dir, signature, ".socket.sock")
}

pub fn event_socket(runtime_dir: &Path, signature: &str) -> Result<PathBuf> {
    socket_path(runtime_dir, signature, ".socket2.sock")
}

fn connect_real_socket(path: &Path, timeout: Duration) -> Result<UnixStream> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|err| Error::new(format!("hyprland socket {}: {err}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!(
            "hyprland socket {} is a symlink",
            path.display()
        )));
    }
    // Socket file type on Linux is not `is_file`. `file_type().is_socket()` is available on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() {
            return Err(Error::new(format!(
                "hyprland socket {} is not a socket",
                path.display()
            )));
        }
    }
    let stream = UnixStream::connect(path)
        .map_err(|err| Error::new(format!("connect {}: {err}", path.display())))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}

/// Longest command this client will send. Ordinary queries stay at 64 bytes.
/// The fullscreen setter is the only longer form, and it is allowlisted.
const MAX_HYPR_COMMAND: usize = 192;

pub fn exchange(path: &Path, command: &str) -> Result<String> {
    if !command_allowed(command) {
        return Err(Error::new(
            "refusing to send an unexpected hyprland command",
        ));
    }
    let mut stream = connect_real_socket(path, Duration::from_secs(2))?;
    stream.write_all(command.as_bytes())?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_HYPR_RESPONSE {
                    return Err(Error::new("hyprland response exceeds 1 MiB"));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::new(format!("hyprland read: {err}"))),
        }
    }
    String::from_utf8(buf).map_err(|_| Error::new("hyprland response is not UTF-8"))
}

pub fn exchange_json(path: &Path, command: &str) -> Result<Value> {
    let text = exchange(path, command)?;
    Ok(serde_json::from_str(text.trim())?)
}

fn command_allowed(command: &str) -> bool {
    if command.is_empty()
        || command.len() > MAX_HYPR_COMMAND
        || command.chars().any(|ch| ch.is_control())
    {
        return false;
    }
    if command.len() <= 64 {
        return true;
    }
    fullscreen_set_address(command).is_some()
}

/// `dispatch hl.dsp.window.fullscreen({ mode = "fullscreen", action = "set", window = "address:0x…" })`
///
/// The address is the only variable part, and it has to be a `0x` hex pointer.
pub fn fullscreen_set_command(address: &str) -> Result<String> {
    if !valid_window_address(address) {
        return Err(Error::new(
            "refusing a window address that is not 0x plus hex",
        ));
    }
    Ok(format!(
        "dispatch hl.dsp.window.fullscreen({{ mode = \"fullscreen\", action = \"set\", window = \"address:{address}\" }})"
    ))
}

pub fn fullscreen_set_address(command: &str) -> Option<&str> {
    const PREFIX: &str = "dispatch hl.dsp.window.fullscreen({ mode = \"fullscreen\", action = \"set\", window = \"address:";
    const SUFFIX: &str = "\" })";
    let rest = command.strip_prefix(PREFIX)?;
    let address = rest.strip_suffix(SUFFIX)?;
    if !valid_window_address(address) {
        return None;
    }
    if command.len() != PREFIX.len() + address.len() + SUFFIX.len() {
        return None;
    }
    Some(address)
}

pub fn valid_window_address(address: &str) -> bool {
    let Some(hex) = address.strip_prefix("0x") else {
        return false;
    };
    (1..=16).contains(&hex.len()) && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn resize_on_border_eval(enabled: bool) -> &'static str {
    if enabled {
        "eval hl.config({ general = { resize_on_border = true } })"
    } else {
        "eval hl.config({ general = { resize_on_border = false } })"
    }
}

pub const RESIZE_ON_BORDER_QUERY: &str = "j/getoption general:resize_on_border";
pub const CURSOR_QUERY: &str = "j/cursorpos";

/// `j/getoption` JSON. Missing or non-bool answers are errors, not a guess.
pub fn parse_resize_on_border(value: &Value) -> Result<bool> {
    let option = value.get("option").and_then(Value::as_str).unwrap_or("");
    if option != "general:resize_on_border" {
        return Err(Error::new(
            "hyprland did not return general:resize_on_border",
        ));
    }
    value
        .get("bool")
        .and_then(Value::as_bool)
        .ok_or_else(|| Error::new("general:resize_on_border was not a boolean"))
}

pub fn parse_cursor(value: &Value) -> Result<(f64, f64)> {
    let x = finite_coord(value.get("x"))?;
    let y = finite_coord(value.get("y"))?;
    Ok((x, y))
}

fn finite_coord(value: Option<&Value>) -> Result<f64> {
    let Some(number) = value.and_then(Value::as_f64) else {
        return Err(Error::new("cursor coordinate was not a number"));
    };
    if !number.is_finite() || !(-1_000_000.0..=1_000_000.0).contains(&number) {
        return Err(Error::new("cursor coordinate is out of range"));
    }
    Ok(number)
}

pub fn parse_monitors(value: &Value) -> Vec<HyprMonitor> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter().filter_map(parse_monitor).collect()
}

fn parse_monitor(item: &Value) -> Option<HyprMonitor> {
    let name = item.get("name")?.as_str()?.trim();
    if name.is_empty() || name.len() > 64 || name.chars().any(|ch| ch.is_control() || ch == '/') {
        return None;
    }
    let id = item.get("id")?.as_i64()?;
    let x = i32_field(item.get("x"))?;
    let y = i32_field(item.get("y"))?;
    let width = i32_field(item.get("width"))?;
    let height = i32_field(item.get("height"))?;
    if width <= 0 || height <= 0 || width > 16_384 || height > 16_384 {
        return None;
    }
    let scale = item.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
    if !scale.is_finite() || !(0.25..=8.0).contains(&scale) {
        return None;
    }
    Some(HyprMonitor {
        id,
        name: name.to_string(),
        x,
        y,
        width,
        height,
        scale,
    })
}

pub fn parse_windows(value: &Value) -> Vec<HyprWindow> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter().filter_map(parse_window).collect()
}

fn parse_window(item: &Value) -> Option<HyprWindow> {
    let address = item.get("address")?.as_str()?.trim();
    if !valid_window_address(address) {
        return None;
    }
    let class = bounded_text(item.get("class").and_then(Value::as_str).unwrap_or(""));
    let title = bounded_text(item.get("title").and_then(Value::as_str).unwrap_or(""));
    let tags = item
        .get("tags")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|tag| tag.as_str())
                .map(bounded_text)
                .filter(|tag| !tag.is_empty())
                .take(32)
                .collect()
        })
        .unwrap_or_default();
    let (at_x, at_y) = pair_i32(item.get("at")).unwrap_or((0, 0));
    let (size_w, size_h) = pair_i32(item.get("size")).unwrap_or((0, 0));
    Some(HyprWindow {
        address: address.to_string(),
        class,
        title,
        pid: window_pid(item),
        xwayland: item
            .get("xwayland")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        fullscreen: item.get("fullscreen").and_then(Value::as_i64).unwrap_or(0),
        tags,
        mapped: item.get("mapped").and_then(Value::as_bool).unwrap_or(false),
        hidden: item.get("hidden").and_then(Value::as_bool).unwrap_or(false),
        monitor_id: item.get("monitor").and_then(Value::as_i64).unwrap_or(-1),
        at_x,
        at_y,
        size_w,
        size_h,
        focus_history: item
            .get("focusHistoryID")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX),
    })
}

fn window_pid(item: &Value) -> Option<u32> {
    item.get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
}

fn bounded_text(value: &str) -> String {
    let trimmed = value.trim();
    let mut out = String::new();
    for ch in trimmed.chars() {
        if ch.is_control() {
            continue;
        }
        out.push(ch);
        if out.len() >= 256 {
            break;
        }
    }
    out
}

fn i32_field(value: Option<&Value>) -> Option<i32> {
    let number = value?.as_i64()?;
    i32::try_from(number).ok()
}

fn pair_i32(value: Option<&Value>) -> Option<(i32, i32)> {
    let list = value?.as_array()?;
    if list.len() < 2 {
        return None;
    }
    Some((i32_field(Some(&list[0]))?, i32_field(Some(&list[1]))?))
}

/// Hyprland accepted the command. A socket success that still says the request
/// is unknown is a failure, so the caller does not pretend the setting changed.
pub fn response_accepted(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("ok") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    !lower.contains("unknown request") && !lower.starts_with("error") && !lower.contains("invalid")
}

pub fn focused_monitor_name(monitors: &Value) -> Option<String> {
    let list = monitors.as_array()?;
    let focused = list
        .iter()
        .find(|item| item.get("focused").and_then(Value::as_bool) == Some(true));
    let chosen = focused.or_else(|| list.first())?;
    let name = chosen.get("name")?.as_str()?.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

pub fn parse_clients(value: &Value) -> Vec<HyprClient> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let address = item.get("address")?.as_str()?.to_string();
            let class = item
                .get("class")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let pid = window_pid(item);
            Some(HyprClient {
                address,
                class,
                title,
                pid,
            })
        })
        .collect()
}

pub fn parse_event(line: &str) -> Option<HyprEvent> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line == "configreloaded" || line.starts_with("configreloaded>>") {
        return Some(HyprEvent::ConfigReloaded);
    }
    if line.starts_with("activewindow>>") || line.starts_with("activewindowv2>>") {
        return Some(HyprEvent::ActiveWindow);
    }
    if let Some(rest) = line.strip_prefix("openwindow>>") {
        let mut parts = split_n(rest, 4);
        if parts.len() < 4 {
            return None;
        }
        let title = parts.pop().unwrap_or_default();
        let class = parts.pop().unwrap_or_default();
        let _workspace = parts.pop();
        let address = parts.pop().unwrap_or_default();
        return Some(HyprEvent::OpenWindow {
            address,
            class,
            title,
        });
    }
    if let Some(rest) = line.strip_prefix("closewindow>>") {
        let address = rest.trim();
        if address.is_empty() {
            return None;
        }
        return Some(HyprEvent::CloseWindow {
            address: address.to_string(),
        });
    }
    if let Some(rest) = line
        .strip_prefix("windowtitlev2>>")
        .or_else(|| line.strip_prefix("windowtitle>>"))
    {
        let (address, title) = split_first(rest)?;
        return Some(HyprEvent::Title { address, title });
    }
    if let Some(rest) = line
        .strip_prefix("focusedmon>>")
        .or_else(|| line.strip_prefix("focusedmonv2>>"))
    {
        let (name, _) = split_first(rest)?;
        if name.is_empty() {
            return None;
        }
        return Some(HyprEvent::FocusedMonitor { name });
    }
    None
}

fn split_n(text: &str, max_parts: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while parts.len() + 1 < max_parts {
        if let Some((head, tail)) = rest.split_once(',') {
            parts.push(head.to_string());
            rest = tail;
        } else {
            break;
        }
    }
    parts.push(rest.to_string());
    parts
}

fn split_first(text: &str) -> Option<(String, String)> {
    let (head, tail) = text.split_once(',')?;
    Some((head.to_string(), tail.to_string()))
}

pub fn connect_events(path: &Path) -> Result<UnixStream> {
    connect_real_socket(path, Duration::from_secs(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn parses_monitors_clients_and_events() {
        let monitors = serde_json::json!([
            {"name": "eDP-2", "focused": false},
            {"name": "DP-1", "focused": true}
        ]);
        assert_eq!(focused_monitor_name(&monitors).as_deref(), Some("DP-1"));
        let clients = serde_json::json!([
            {"address": "0xabc", "class": "retroarch", "title": "RetroArch", "pid": 42}
        ]);
        let parsed = parse_clients(&clients);
        assert_eq!(parsed[0].class, "retroarch");
        assert_eq!(parsed[0].pid, Some(42));
        assert_eq!(
            parse_event("openwindow>>0x1,1,retroarch,Super Mario, World"),
            Some(HyprEvent::OpenWindow {
                address: "0x1".into(),
                class: "retroarch".into(),
                title: "Super Mario, World".into(),
            })
        );
        assert_eq!(
            parse_event("closewindow>>0x1"),
            Some(HyprEvent::CloseWindow {
                address: "0x1".into()
            })
        );
        assert_eq!(
            parse_event("windowtitlev2>>0x1,New, Title"),
            Some(HyprEvent::Title {
                address: "0x1".into(),
                title: "New, Title".into(),
            })
        );
        assert_eq!(
            parse_event("focusedmon>>DP-1,3"),
            Some(HyprEvent::FocusedMonitor {
                name: "DP-1".into()
            })
        );
        assert_eq!(
            parse_event("activewindow>>retroarch,Title"),
            Some(HyprEvent::ActiveWindow)
        );
        assert_eq!(
            parse_event("activewindowv2>>0xabc"),
            Some(HyprEvent::ActiveWindow)
        );
        assert_eq!(
            parse_event("configreloaded"),
            Some(HyprEvent::ConfigReloaded)
        );
        assert!(validate_signature("abc_DEF-1").is_ok());
        assert!(validate_signature("../x").is_err());

        let option =
            serde_json::json!({"option": "general:resize_on_border", "bool": true, "set": true});
        assert!(parse_resize_on_border(&option).unwrap());
        assert!(parse_resize_on_border(
            &serde_json::json!({"option": "general:gaps_in", "int": 5})
        )
        .is_err());
        assert_eq!(
            parse_cursor(&serde_json::json!({"x": 960.0, "y": 12})).unwrap(),
            (960.0, 12.0)
        );
        assert!(parse_cursor(&serde_json::json!({"x": null, "y": 1})).is_err());

        let set = fullscreen_set_command("0xabc").unwrap();
        assert_eq!(fullscreen_set_address(&set), Some("0xabc"));
        assert!(set.len() > 64);
        assert!(command_allowed(&set));
        assert!(fullscreen_set_command("0xabc\"; os.execute(\"id\")").is_err());
        assert!(fullscreen_set_address(
            "dispatch hl.dsp.window.fullscreen({ mode = \"fullscreen\", action = \"set\", window = \"address:0xabc\"; os.execute(1)\" })"
        )
        .is_none());
        assert!(!command_allowed(&format!(
            "dispatch hl.dsp.window.fullscreen({{ mode = \"fullscreen\", action = \"set\", window = \"address:0x{}\" }})",
            "ab".repeat(40)
        )));
        assert!(command_allowed(resize_on_border_eval(false)));
        assert!(resize_on_border_eval(false).len() <= 64);
        assert!(response_accepted("ok"));
        assert!(!response_accepted("unknown request"));

        let monitors = serde_json::json!([
            {"id": 0, "name": "eDP-2", "x": 960, "y": 0, "width": 1920, "height": 1080, "scale": 1}
        ]);
        let parsed_monitors = parse_monitors(&monitors);
        assert_eq!(parsed_monitors[0].name, "eDP-2");
        assert_eq!(parsed_monitors[0].x, 960);
        let windows = serde_json::json!([{
            "address": "0xabc",
            "class": "steam_app_0",
            "title": "THE HOUSE OF THE DEAD 2: Remake",
            "xwayland": true,
            "fullscreen": 0,
            "tags": ["game"],
            "mapped": true,
            "hidden": false,
            "monitor": 0,
            "at": [960, 0],
            "size": [1920, 1080],
            "focusHistoryID": 0,
            "pid": 42
        }]);
        let parsed = parse_windows(&windows);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].pid, Some(42));
        assert!(parsed[0].xwayland);
        assert_eq!(parsed[0].tags, vec!["game".to_string()]);
        assert_eq!(parsed[0].size_w, 1920);
        assert!(
            parse_windows(&serde_json::json!([{"address": "not-an-address", "mapped": true}]))
                .is_empty()
        );
    }

    #[test]
    fn command_round_trip_on_a_temp_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hypr.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0_u8; 64];
            let n = stream.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"j/monitors");
            stream
                .write_all(br#"[{"name":"DP-1","focused":true}]"#)
                .unwrap();
        });
        let value = exchange_json(&path, "j/monitors").unwrap();
        assert_eq!(focused_monitor_name(&value).as_deref(), Some("DP-1"));
        server.join().unwrap();
    }
}
