//! Hyprland command socket.
//!
//! [`session`] is the only function that reads `HYPRLAND_INSTANCE_SIGNATURE`.
//! A `hyprctl` binary on disk is not a session. Tests build a socket of their
//! own and never call [`session`], so they do not touch a live compositor.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::hyprland;
use crate::resize_guard::ResizeIo;

pub use crate::hyprland::{HyprMonitor, HyprWindow};

pub struct HyprLink {
    pub instance: String,
    pub socket: PathBuf,
}

/// `None` unless both a validated instance signature and a real command
/// socket are present. The socket path is not opened here.
pub fn open_link(instance: Option<String>, socket: Option<PathBuf>) -> Option<HyprLink> {
    Some(HyprLink {
        instance: instance?,
        socket: socket?,
    })
}

/// The Hyprland session this process is inside, if any.
pub fn session() -> Option<HyprLink> {
    let instance = hyprland::instance_signature()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let socket = hyprland::command_socket(Path::new(&runtime), &instance).ok()?;
    if !real_socket(&socket) {
        return None;
    }
    open_link(Some(instance), Some(socket))
}

pub fn real_socket(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        meta.file_type().is_socket()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub struct HyprIo<'a> {
    socket: &'a Path,
}

impl<'a> HyprIo<'a> {
    pub fn new(socket: &'a Path) -> Self {
        Self { socket }
    }
}

impl ResizeIo for HyprIo<'_> {
    fn read_resize_on_border(&mut self) -> Result<bool> {
        let value = hyprland::exchange_json(self.socket, hyprland::RESIZE_ON_BORDER_QUERY)?;
        hyprland::parse_resize_on_border(&value)
    }

    fn set_resize_on_border(&mut self, enabled: bool) -> Result<()> {
        accept(hyprland::exchange(
            self.socket,
            hyprland::resize_on_border_eval(enabled),
        )?)
    }
}

pub fn clients_and_monitors(socket: &Path) -> Result<(Vec<HyprWindow>, Vec<HyprMonitor>)> {
    let clients = hyprland::exchange_json(socket, "j/clients")?;
    let monitors = hyprland::exchange_json(socket, "j/monitors")?;
    Ok((
        hyprland::parse_windows(&clients),
        hyprland::parse_monitors(&monitors),
    ))
}

pub fn cursor_pos(socket: &Path) -> Result<(f64, f64)> {
    let value = hyprland::exchange_json(socket, hyprland::CURSOR_QUERY)?;
    hyprland::parse_cursor(&value)
}

pub fn fullscreen_set(socket: &Path, address: &str) -> Result<()> {
    let command = hyprland::fullscreen_set_command(address)?;
    accept(hyprland::exchange(socket, &command)?)
}

fn accept(text: String) -> Result<()> {
    if hyprland::response_accepted(&text) {
        Ok(())
    } else {
        Err(Error::new("hyprland rejected the command"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn a_session_needs_both_a_signature_and_a_socket() {
        assert!(open_link(None, Some(PathBuf::from("/tmp/sock"))).is_none());
        assert!(open_link(Some("abc".into()), None).is_none());
        let link = open_link(Some("abc".into()), Some(PathBuf::from("/tmp/sock"))).unwrap();
        assert_eq!(link.instance, "abc");
    }

    #[test]
    fn a_regular_file_or_symlink_is_not_a_hyprland_socket() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-socket");
        std::fs::write(&file, b"no").unwrap();
        assert!(!real_socket(&file));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(!real_socket(&link));
    }

    #[test]
    fn commands_use_the_allowlisted_socket_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake.sock");
        let state = Arc::new(Mutex::new(FakeState {
            resize: true,
            commands: Vec::new(),
        }));
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let background = Arc::clone(&state);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_for_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => serve(stream, &background),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut io = HyprIo::new(&path);
        assert!(io.read_resize_on_border().unwrap());
        io.set_resize_on_border(false).unwrap();
        assert!(!io.read_resize_on_border().unwrap());
        assert_eq!(cursor_pos(&path).unwrap(), (1010.0, 10.0));
        fullscreen_set(&path, "0xabc").unwrap();
        assert!(fullscreen_set(&path, "not-an-address").is_err());

        let commands = state.lock().unwrap().commands.clone();
        assert!(commands.iter().any(|cmd| cmd == "j/cursorpos"));
        assert!(commands.iter().any(|cmd| {
            cmd == "dispatch hl.dsp.window.fullscreen({ mode = \"fullscreen\", action = \"set\", window = \"address:0xabc\" })"
        }));
        assert!(commands
            .iter()
            .any(|cmd| cmd == hyprland::resize_on_border_eval(false)));
        stop.store(true, Ordering::SeqCst);
        let _ = thread.join();
    }

    struct FakeState {
        resize: bool,
        commands: Vec<String>,
    }

    fn serve(mut stream: std::os::unix::net::UnixStream, state: &Mutex<FakeState>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 256];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => return,
            }
        }
        let command = String::from_utf8_lossy(&buf).into_owned();
        let reply = {
            let mut state = state.lock().unwrap();
            state.commands.push(command.clone());
            if command == hyprland::RESIZE_ON_BORDER_QUERY {
                format!(
                    "{{\"option\":\"general:resize_on_border\",\"bool\":{},\"set\":true}}",
                    state.resize
                )
            } else if command == hyprland::resize_on_border_eval(false) {
                state.resize = false;
                "ok".to_string()
            } else if command == hyprland::resize_on_border_eval(true) {
                state.resize = true;
                "ok".to_string()
            } else if command == hyprland::CURSOR_QUERY {
                "{\"x\":1010,\"y\":10}".to_string()
            } else if command.starts_with("dispatch hl.dsp.window.fullscreen(") {
                "ok".to_string()
            } else {
                "unknown request".to_string()
            }
        };
        let _ = stream.write_all(reply.as_bytes());
    }
}
