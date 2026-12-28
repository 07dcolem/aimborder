//! Length-capped newline JSON over a `0600` Unix socket.

use std::io::{Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::limits::{IPC_TIMEOUT_SECS, MAX_IPC_BYTES};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Show,
    Hide,
    Toggle,
    Cycle,
    Preset {
        name: String,
    },
    Profile {
        name: String,
    },
    Set {
        #[serde(default)]
        primary_color: Option<String>,
        #[serde(default)]
        primary_width: Option<f32>,
        #[serde(default)]
        outer_enabled: Option<bool>,
        #[serde(default)]
        outer_color: Option<String>,
        #[serde(default)]
        outer_width: Option<f32>,
        #[serde(default)]
        aspect: Option<String>,
        #[serde(default)]
        sidebar_color: Option<String>,
        #[serde(default)]
        image: Option<String>,
        #[serde(default)]
        clear_image: bool,
        #[serde(default)]
        monitor: Option<String>,
        #[serde(default)]
        delay_ms: Option<u64>,
        #[serde(default)]
        auto: Option<bool>,
        #[serde(default)]
        save: bool,
    },
    Status,
    Reload,
    Quit,
    /// Start the lightgun driver if it is not already running.
    DriverStart,
    /// Stop the lightgun driver AimBorder can identify.
    DriverStop,
    /// Hide the border, run calibration, then restore the previous state.
    DriverCalibrate,
    /// Change only the daemon's driver auto-start flag.
    ///
    /// Unlike `Reload`, this leaves live border settings and visibility alone.
    DriverAutostart {
        enabled: bool,
    },
    /// Set player 1 recoil, and restart a normal driver so it takes effect.
    DriverRecoil {
        enabled: bool,
    },
    /// Set player 2 recoil, and restart a normal driver so it takes effect.
    ///
    /// `enabled` of `None` flips the current `EnableRecoilP2` digit. The daemon
    /// reads and writes that digit under the driver lock.
    DriverRecoilP2 {
        enabled: Option<bool>,
    },
}

impl Request {
    pub fn set_fields(&self) -> Option<SetFields> {
        match self {
            Self::Set {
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
            } => Some(SetFields {
                primary_color: primary_color.clone(),
                primary_width: *primary_width,
                outer_enabled: *outer_enabled,
                outer_color: outer_color.clone(),
                outer_width: *outer_width,
                aspect: aspect.clone(),
                sidebar_color: sidebar_color.clone(),
                image: image.clone(),
                clear_image: *clear_image,
                monitor: monitor.clone(),
                delay_ms: *delay_ms,
                auto: *auto,
                save: *save,
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetFields {
    pub primary_color: Option<String>,
    pub primary_width: Option<f32>,
    pub outer_enabled: Option<bool>,
    pub outer_color: Option<String>,
    pub outer_width: Option<f32>,
    pub aspect: Option<String>,
    pub sidebar_color: Option<String>,
    pub image: Option<String>,
    pub clear_image: bool,
    pub monitor: Option<String>,
    pub delay_ms: Option<u64>,
    pub auto: Option<bool>,
    pub save: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusReport {
    pub running: bool,
    pub visible: bool,
    pub aspect: String,
    pub preset: Option<String>,
    pub profile: Option<String>,
    pub monitor: String,
    pub primary_color: String,
    pub primary_width: f64,
    pub outer_enabled: bool,
    pub outer_color: String,
    pub outer_width: f64,
    pub image_path: Option<String>,
    pub auto_enabled: bool,
    pub auto_matched: bool,
    pub presets: Vec<String>,
    pub profiles: Vec<String>,
    /// Absent when an older daemon does not report the lightgun driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<crate::driver::DriverStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusReport>,
    /// Short success text for driver commands. Empty for border commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Response {
    pub fn ok(status: StatusReport) -> Self {
        Self {
            ok: true,
            error: None,
            status: Some(status),
            message: None,
        }
    }

    pub fn fail(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
            status: None,
            message: None,
        }
    }

    pub fn done(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            error: None,
            status: None,
            message: Some(message.into()),
        }
    }
}

#[derive(Debug)]
pub struct BoundSocket {
    pub listener: UnixListener,
    pub path: PathBuf,
    dev: u64,
    ino: u64,
}

impl BoundSocket {
    pub fn cleanup(&self) {
        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        use std::os::unix::fs::MetadataExt;
        if !meta.file_type().is_socket() || meta.dev() != self.dev || meta.ino() != self.ino {
            return;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub fn bind_socket(path: &Path) -> Result<BoundSocket> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| Error::new("socket path has no parent directory"))?;
    fsutil::validate_socket_parent(parent)?;
    clear_stale_socket(path)?;

    let listener = fsutil::with_socket_umask(|| {
        UnixListener::bind(path)
            .map_err(|err| Error::new(format!("bind {}: {err}", path.display())))
    })?;
    match fsutil::private_socket_stat(path) {
        Ok(stat) => Ok(BoundSocket {
            listener,
            path: path.to_path_buf(),
            dev: stat.st_dev,
            ino: stat.st_ino,
        }),
        Err(err) => {
            if let Ok(stat) = fsutil::owned_socket_stat(path) {
                drop(listener);
                let _ = remove_if_inode(path, stat.st_dev, stat.st_ino);
            }
            Err(err)
        }
    }
}

fn clear_stale_socket(path: &Path) -> Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(Error::new(format!("socket {}: {err}", path.display())));
        }
    };
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!(
            "{} is a symlink; refusing to use it as the control socket",
            path.display()
        )));
    }
    if !meta.file_type().is_socket() {
        return Err(Error::new(format!(
            "{} exists and is not a socket",
            path.display()
        )));
    }
    use std::os::unix::fs::MetadataExt;
    if meta.uid() != fsutil::current_uid() {
        return Err(Error::new(format!(
            "{} is owned by another user",
            path.display()
        )));
    }
    match UnixStream::connect(path) {
        Ok(_live) => Err(Error::new(
            "aimborder is already running (control socket is accepting connections)",
        )),
        Err(_) => {
            let again = std::fs::symlink_metadata(path)?;
            if again.file_type().is_symlink() || !again.file_type().is_socket() {
                return Err(Error::new(format!(
                    "{} changed while checking the stale socket",
                    path.display()
                )));
            }
            if again.uid() != meta.uid() || again.dev() != meta.dev() || again.ino() != meta.ino() {
                return Err(Error::new(format!(
                    "{} changed while checking the stale socket",
                    path.display()
                )));
            }
            std::fs::remove_file(path)
                .map_err(|err| Error::new(format!("remove stale socket {}: {err}", path.display())))
        }
    }
}

fn remove_if_inode(path: &Path, dev: u64, ino: u64) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    use std::os::unix::fs::MetadataExt;
    if meta.file_type().is_symlink() || meta.dev() != dev || meta.ino() != ino {
        return Ok(());
    }
    std::fs::remove_file(path)?;
    Ok(())
}

pub fn write_request(stream: &mut UnixStream, request: &Request) -> Result<()> {
    let bytes = serde_json::to_vec(request)?;
    write_frame(stream, &bytes)
}

pub fn read_request(stream: &mut UnixStream) -> Result<Request> {
    let bytes = read_frame(stream)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn write_response(stream: &mut UnixStream, response: &Response) -> Result<()> {
    let bytes = serde_json::to_vec(response)?;
    if bytes.len() + 1 > MAX_IPC_BYTES {
        let fallback = Response::fail("response exceeds 8 KiB");
        let bytes = serde_json::to_vec(&fallback)?;
        return write_frame(stream, &bytes);
    }
    write_frame(stream, &bytes)
}

pub fn read_response(stream: &mut UnixStream) -> Result<Response> {
    let bytes = read_frame(stream)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn transact(path: &Path, request: &Request, timeout: Duration) -> Result<Response> {
    let mut stream = UnixStream::connect(path)
        .map_err(|err| Error::new(format!("connect {}: {err}", path.display())))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write_request(&mut stream, request)?;
    read_response(&mut stream)
}

pub fn transact_default(path: &Path, request: &Request) -> Result<Response> {
    transact(path, request, Duration::from_secs(IPC_TIMEOUT_SECS))
}

fn write_frame(stream: &mut UnixStream, payload: &[u8]) -> Result<()> {
    if payload.len() + 1 > MAX_IPC_BYTES {
        return Err(Error::new("ipc message exceeds 8 KiB"));
    }
    stream.write_all(payload)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(())
}

fn read_frame(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    let mut chunk = [0_u8; 512];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => {
                if payload.is_empty() {
                    return Err(Error::new("ipc connection closed"));
                }
                break;
            }
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::new(format!("ipc read: {err}"))),
        };
        for &byte in &chunk[..n] {
            if byte == b'\n' {
                return Ok(payload);
            }
            if payload.len() + 1 >= MAX_IPC_BYTES {
                return Err(Error::new("ipc message exceeds 8 KiB"));
            }
            payload.push(byte);
        }
    }
    Ok(payload)
}

pub fn configure_timeouts(stream: &mut UnixStream) -> Result<()> {
    let timeout = Duration::from_secs(IPC_TIMEOUT_SECS);
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::thread;

    #[test]
    fn socket_is_private_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("aimborder.sock");
        let bound = bind_socket(&path).unwrap();
        let mode = std::fs::symlink_metadata(&path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let listener = bound.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            configure_timeouts(&mut stream).unwrap();
            let request = read_request(&mut stream).unwrap();
            assert!(matches!(request, Request::Status));
            let status = StatusReport {
                running: true,
                visible: false,
                aspect: "16:9".into(),
                preset: None,
                profile: None,
                monitor: "focused".into(),
                primary_color: "#FFFFFF".into(),
                primary_width: 2.0,
                outer_enabled: true,
                outer_color: "#000000".into(),
                outer_width: 3.0,
                image_path: None,
                auto_enabled: false,
                auto_matched: false,
                presets: vec!["default".into()],
                profiles: vec![],
                driver: None,
            };
            write_response(&mut stream, &Response::ok(status)).unwrap();
        });
        let response = transact_default(&path, &Request::Status).unwrap();
        assert!(response.ok);
        let status = response.status.unwrap();
        assert!(status.running);
        assert!(!status.visible);
        assert_eq!(status.primary_color, "#FFFFFF");
        server.join().unwrap();
        drop(bound);
        assert!(!path.exists());
    }

    #[test]
    fn rejects_oversize_payload_and_loose_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = bind_socket(&dir.path().join("aimborder.sock")).unwrap_err();
        assert!(err.to_string().contains("writable"), "{err}");

        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let bound = bind_socket(&dir.path().join("aimborder.sock")).unwrap();
        let listener = bound.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            listener.set_nonblocking(false).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            configure_timeouts(&mut stream).unwrap();
            let err = read_request(&mut stream).unwrap_err();
            write_response(&mut stream, &Response::fail(err.to_string())).unwrap();
        });
        let mut client = UnixStream::connect(&bound.path).unwrap();
        configure_timeouts(&mut client).unwrap();
        let blob = vec![b'a'; MAX_IPC_BYTES + 8];
        client.write_all(&blob).unwrap();
        let response = read_response(&mut client).unwrap();
        assert!(!response.ok);
        assert!(response.error.unwrap().contains("8 KiB"));
        server.join().unwrap();
    }

    #[test]
    fn refuses_symlink_socket_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let real = dir.path().join("real.sock");
        let _listener = UnixListener::bind(&real).unwrap();
        let link = dir.path().join("aimborder.sock");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(bind_socket(&link).is_err());
    }

    #[test]
    fn request_json_round_trip() {
        let request = Request::Set {
            primary_color: Some("#00FFFF".into()),
            primary_width: Some(2.5),
            outer_enabled: Some(false),
            outer_color: None,
            outer_width: None,
            aspect: Some("4:3".into()),
            sidebar_color: None,
            image: None,
            clear_image: true,
            monitor: Some("all".into()),
            delay_ms: Some(10),
            auto: Some(true),
            save: true,
        };
        let (mut a, mut b) = UnixStream::pair().unwrap();
        configure_timeouts(&mut a).unwrap();
        configure_timeouts(&mut b).unwrap();
        write_request(&mut a, &request).unwrap();
        let decoded = read_request(&mut b).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn driver_recoil_p2_request_round_trips() {
        for request in [
            Request::DriverRecoil { enabled: true },
            Request::DriverRecoilP2 {
                enabled: Some(true),
            },
            Request::DriverRecoilP2 {
                enabled: Some(false),
            },
            Request::DriverRecoilP2 { enabled: None },
        ] {
            let bytes = serde_json::to_vec(&request).unwrap();
            let decoded: Request = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(decoded, request);
        }
        let p1 = serde_json::to_string(&Request::DriverRecoil { enabled: false }).unwrap();
        assert!(p1.contains("\"cmd\":\"driver_recoil\""));
        assert!(!p1.contains("recoil_p2"));
        let p2 = serde_json::to_string(&Request::DriverRecoilP2 {
            enabled: Some(true),
        })
        .unwrap();
        assert!(p2.contains("\"cmd\":\"driver_recoil_p2\""));
        assert!(p2.contains("\"enabled\":true"));
        let toggle = serde_json::to_string(&Request::DriverRecoilP2 { enabled: None }).unwrap();
        assert!(toggle.contains("\"cmd\":\"driver_recoil_p2\""));
        assert!(toggle.contains("\"enabled\":null"));
    }
}
