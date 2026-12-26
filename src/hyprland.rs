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

pub fn exchange(path: &Path, command: &str) -> Result<String> {
    if command.is_empty() || command.len() > 64 || command.chars().any(|ch| ch.is_control()) {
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
            let pid = item
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok());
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
        assert!(parse_event("activewindow>>retroarch,Title").is_none());
        assert!(validate_signature("abc_DEF-1").is_ok());
        assert!(validate_signature("../x").is_err());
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
