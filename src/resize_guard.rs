//! Turn Hyprland `general:resize_on_border` off while the border is shown.
//!
//! The saved value is written before the setting changes. A crash leaves that
//! file, and the next start (or `aimborder hide` with no daemon) puts it back
//! only when the live value is still the `false` this program set. A failed
//! write keeps the file unless a following read shows the setting is still
//! on. The file is tied to one Hyprland instance signature. This module does
//! not know whether the caller is talking to a real compositor.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::fsutil;
use crate::hyprland::validate_signature;

const RECORD_NAME: &str = "hypr-resize.json";
const MAX_RECORD_BYTES: u64 = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeRecord {
    pub instance: String,
    pub resize_on_border: bool,
}

pub trait ResizeIo {
    fn read_resize_on_border(&mut self) -> Result<bool>;
    fn set_resize_on_border(&mut self, enabled: bool) -> Result<()>;
}

/// In-memory hold for one running daemon. `held` is the value to restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeHold {
    instance: String,
    held: Option<bool>,
}

impl ResizeHold {
    pub fn new(instance: impl Into<String>) -> Self {
        Self {
            instance: instance.into(),
            held: None,
        }
    }

    pub fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    /// The border became visible. A second call while it stays visible does
    /// not replace the saved original with `false`.
    pub fn on_shown(&mut self, io: &mut dyn ResizeIo, state_dir: &Path) -> Result<()> {
        if self.held.is_some() {
            return Ok(());
        }
        if let Some(record) = load_record(state_dir)? {
            if record.instance == self.instance {
                if record.resize_on_border {
                    let live = io.read_resize_on_border()?;
                    if live {
                        io.set_resize_on_border(false)?;
                    }
                }
                self.held = Some(record.resize_on_border);
                return Ok(());
            }
            // A record from another Hyprland session must not be applied here.
            clear_record(state_dir)?;
        }
        let live = io.read_resize_on_border()?;
        if !live {
            self.held = Some(false);
            return Ok(());
        }
        store_record(
            state_dir,
            &ResizeRecord {
                instance: self.instance.clone(),
                resize_on_border: true,
            },
        )?;
        if let Err(err) = io.set_resize_on_border(false) {
            // A timeout can return after Hyprland has already applied `false`.
            // Drop the record only when a read shows the setting is still on.
            match io.read_resize_on_border() {
                Ok(true) => {
                    let _ = clear_record(state_dir);
                }
                Ok(false) | Err(_) => {
                    self.held = Some(true);
                }
            }
            return Err(err);
        }
        self.held = Some(true);
        Ok(())
    }

    /// The border was hidden, or the process is exiting on purpose.
    /// A failed restore keeps `held` so a later hide or exit can retry.
    pub fn on_hidden(&mut self, io: &mut dyn ResizeIo, state_dir: &Path) -> Result<()> {
        let Some(original) = self.held else {
            return Ok(());
        };
        restore_original(original, io, state_dir)?;
        self.held = None;
        Ok(())
    }

    /// A config reload puts the configured value back. Adopt that value and,
    /// while the border is still shown, turn edge resize off again.
    pub fn on_reloaded(&mut self, io: &mut dyn ResizeIo, state_dir: &Path) -> Result<()> {
        if self.held.is_none() {
            return Ok(());
        }
        let configured = io.read_resize_on_border()?;
        if configured {
            store_record(
                state_dir,
                &ResizeRecord {
                    instance: self.instance.clone(),
                    resize_on_border: true,
                },
            )?;
            io.set_resize_on_border(false)?;
            self.held = Some(true);
        } else {
            clear_record(state_dir)?;
            self.held = Some(false);
        }
        Ok(())
    }
}

/// Startup, or `hide` when no daemon is running. Does nothing when no record
/// exists. A record from another Hyprland instance is removed and not applied.
pub fn recover(instance: Option<&str>, io: &mut dyn ResizeIo, state_dir: &Path) -> Result<()> {
    let Some(record) = load_record(state_dir)? else {
        return Ok(());
    };
    let Some(instance) = instance else {
        return Ok(());
    };
    if validate_signature(instance).is_err() || record.instance != instance {
        clear_record(state_dir)?;
        return Ok(());
    }
    if !record.resize_on_border {
        clear_record(state_dir)?;
        return Ok(());
    }
    restore_original(true, io, state_dir)
}

fn restore_original(original: bool, io: &mut dyn ResizeIo, state_dir: &Path) -> Result<()> {
    if !original {
        clear_record(state_dir)?;
        return Ok(());
    }
    let live = io.read_resize_on_border()?;
    if live {
        // The user changed it after we turned it off. Leave their value.
        clear_record(state_dir)?;
        return Ok(());
    }
    io.set_resize_on_border(true)?;
    clear_record(state_dir)
}

pub fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RECORD_NAME)
}

/// True only for a regular file. A symlink or a missing path is not a record.
pub fn record_present(state_dir: &Path) -> bool {
    match std::fs::symlink_metadata(record_path(state_dir)) {
        Ok(meta) => meta.is_file() && !meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

fn load_record(state_dir: &Path) -> Result<Option<ResizeRecord>> {
    let path = record_path(state_dir);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(Error::new("resize record is a symlink"));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(Error::new(format!("resize record: {err}"))),
    }
    let bytes = fsutil::read_limited(&path, MAX_RECORD_BYTES)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    parse_record(&value).map(Some)
}

fn parse_record(value: &Value) -> Result<ResizeRecord> {
    if value.get("v").and_then(Value::as_u64) != Some(1) {
        return Err(Error::new("resize record has an unexpected version"));
    }
    let instance = value.get("instance").and_then(Value::as_str).unwrap_or("");
    validate_signature(instance)?;
    let resize_on_border = value
        .get("resize_on_border")
        .and_then(Value::as_bool)
        .ok_or_else(|| Error::new("resize record is missing resize_on_border"))?;
    Ok(ResizeRecord {
        instance: instance.to_string(),
        resize_on_border,
    })
}

fn store_record(state_dir: &Path, record: &ResizeRecord) -> Result<()> {
    validate_signature(&record.instance)?;
    fsutil::ensure_private_dir(state_dir)?;
    let bytes = serde_json::to_vec(&json!({
        "v": 1,
        "instance": record.instance,
        "resize_on_border": record.resize_on_border,
    }))?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(Error::new("resize record is too large"));
    }
    fsutil::write_private_file(&record_path(state_dir), &bytes)
}

fn clear_record(state_dir: &Path) -> Result<()> {
    fsutil::remove_private_file(&record_path(state_dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Default)]
    struct Fake {
        value: bool,
        fail_read: bool,
        fail_write: bool,
        /// The write updates `value`, then returns an error.
        apply_before_error: bool,
        /// Fail once `reads` is greater than this count. `None` does not.
        fail_read_after: Option<u32>,
        reads: u32,
        writes: Vec<bool>,
    }

    impl ResizeIo for Fake {
        fn read_resize_on_border(&mut self) -> Result<bool> {
            self.reads = self.reads.saturating_add(1);
            if self.fail_read || self.fail_read_after.is_some_and(|limit| self.reads > limit) {
                return Err(Error::new("read failed"));
            }
            Ok(self.value)
        }

        fn set_resize_on_border(&mut self, enabled: bool) -> Result<()> {
            if self.fail_write || self.apply_before_error {
                if self.apply_before_error {
                    self.value = enabled;
                    self.writes.push(enabled);
                }
                return Err(Error::new("write failed"));
            }
            self.value = enabled;
            self.writes.push(enabled);
            Ok(())
        }
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn show_persists_true_then_sets_false_and_a_second_show_keeps_it() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        hold.on_shown(&mut io, dir.path()).unwrap();
        assert_eq!(io.writes, vec![false]);
        assert!(!io.value);
        let saved = load_record(dir.path()).unwrap().unwrap();
        assert!(saved.resize_on_border);
        assert_eq!(saved.instance, "instance-1");
        let mode = std::fs::metadata(record_path(dir.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        hold.on_shown(&mut io, dir.path()).unwrap();
        assert_eq!(io.writes, vec![false]);
        assert!(load_record(dir.path()).unwrap().unwrap().resize_on_border);
    }

    #[test]
    fn already_false_is_left_false_and_not_recorded() {
        let dir = dir();
        let mut io = Fake::default();
        let mut hold = ResizeHold::new("instance-1");
        hold.on_shown(&mut io, dir.path()).unwrap();
        assert!(io.writes.is_empty());
        assert!(load_record(dir.path()).unwrap().is_none());
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert!(io.writes.is_empty());
    }

    #[test]
    fn read_or_persist_failure_does_not_change_the_setting() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            fail_read: true,
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        assert!(hold.on_shown(&mut io, dir.path()).is_err());
        assert!(io.writes.is_empty());
        assert!(load_record(dir.path()).unwrap().is_none());

        io.fail_read = false;
        io.fail_write = true;
        assert!(hold.on_shown(&mut io, dir.path()).is_err());
        assert!(io.value);
        assert!(load_record(dir.path()).unwrap().is_none());
        assert!(!hold.is_holding());
    }

    #[test]
    fn a_failed_write_keeps_the_record_unless_the_setting_is_still_on() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            apply_before_error: true,
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        assert!(hold.on_shown(&mut io, dir.path()).is_err());
        assert!(!io.value);
        assert_eq!(hold.held, Some(true));
        assert!(load_record(dir.path()).unwrap().unwrap().resize_on_border);

        io.apply_before_error = false;
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert!(io.value);
        assert!(!hold.is_holding());
        assert!(load_record(dir.path()).unwrap().is_none());
    }

    #[test]
    fn an_unreadable_write_keeps_the_record_for_a_later_restore() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            fail_write: true,
            fail_read_after: Some(1),
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        assert!(hold.on_shown(&mut io, dir.path()).is_err());
        assert!(io.value);
        assert!(io.writes.is_empty());
        assert_eq!(hold.held, Some(true));
        assert!(load_record(dir.path()).unwrap().unwrap().resize_on_border);

        io.fail_write = false;
        io.fail_read_after = None;
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert!(io.value);
        assert!(io.writes.is_empty());
        assert!(!hold.is_holding());
        assert!(load_record(dir.path()).unwrap().is_none());
    }

    #[test]
    fn hide_keeps_the_hold_when_restore_fails_and_a_later_hide_retries() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        hold.on_shown(&mut io, dir.path()).unwrap();
        io.fail_write = true;
        assert!(hold.on_hidden(&mut io, dir.path()).is_err());
        assert_eq!(hold.held, Some(true));
        assert!(!io.value);
        assert!(load_record(dir.path()).unwrap().unwrap().resize_on_border);

        io.fail_read = true;
        assert!(hold.on_hidden(&mut io, dir.path()).is_err());
        assert!(hold.is_holding());
        assert!(!io.value);

        io.fail_read = false;
        io.fail_write = false;
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert!(io.value);
        assert!(!hold.is_holding());
        assert!(load_record(dir.path()).unwrap().is_none());
        assert_eq!(io.writes, vec![false, true]);

        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert_eq!(io.writes, vec![false, true]);
    }

    #[test]
    fn hide_restores_only_while_the_live_value_is_still_false() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        hold.on_shown(&mut io, dir.path()).unwrap();
        io.value = true;
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert_eq!(io.writes, vec![false]);
        assert!(io.value);
        assert!(load_record(dir.path()).unwrap().is_none());

        io.value = true;
        hold.on_shown(&mut io, dir.path()).unwrap();
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert_eq!(io.writes, vec![false, false, true]);
        assert!(load_record(dir.path()).unwrap().is_none());
    }

    #[test]
    fn crash_record_restores_on_the_same_instance_only() {
        let dir = dir();
        store_record(
            dir.path(),
            &ResizeRecord {
                instance: "instance-1".into(),
                resize_on_border: true,
            },
        )
        .unwrap();
        let mut other = Fake {
            value: false,
            ..Fake::default()
        };
        recover(Some("instance-2"), &mut other, dir.path()).unwrap();
        assert!(other.writes.is_empty());
        assert!(!other.value);
        assert!(load_record(dir.path()).unwrap().is_none());

        store_record(
            dir.path(),
            &ResizeRecord {
                instance: "instance-1".into(),
                resize_on_border: true,
            },
        )
        .unwrap();
        let mut same = Fake {
            value: false,
            ..Fake::default()
        };
        recover(Some("instance-1"), &mut same, dir.path()).unwrap();
        assert_eq!(same.writes, vec![true]);
        assert!(load_record(dir.path()).unwrap().is_none());

        store_record(
            dir.path(),
            &ResizeRecord {
                instance: "instance-1".into(),
                resize_on_border: true,
            },
        )
        .unwrap();
        let mut gone = Fake {
            value: false,
            ..Fake::default()
        };
        recover(None, &mut gone, dir.path()).unwrap();
        assert!(gone.writes.is_empty());
        assert!(load_record(dir.path()).unwrap().is_some());
    }

    #[test]
    fn reload_picks_up_the_configured_value_while_the_border_is_shown() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut hold = ResizeHold::new("instance-1");
        hold.on_shown(&mut io, dir.path()).unwrap();
        io.value = true;
        hold.on_reloaded(&mut io, dir.path()).unwrap();
        assert!(!io.value);
        assert_eq!(hold.held, Some(true));

        io.value = false;
        hold.on_reloaded(&mut io, dir.path()).unwrap();
        assert!(!io.value);
        assert_eq!(hold.held, Some(false));
        assert!(load_record(dir.path()).unwrap().is_none());
        hold.on_hidden(&mut io, dir.path()).unwrap();
        assert!(!io.value);
    }

    #[test]
    fn disconnected_hold_never_touches_io() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        recover(None, &mut io, dir.path()).unwrap();
        assert!(io.writes.is_empty());
        assert!(load_record(dir.path()).unwrap().is_none());
    }

    #[test]
    fn symlink_record_is_not_a_saved_value() {
        let dir = dir();
        let real = dir.path().join("elsewhere.json");
        std::fs::write(
            &real,
            b"{\"v\":1,\"instance\":\"instance-1\",\"resize_on_border\":true}",
        )
        .unwrap();
        std::os::unix::fs::symlink(&real, record_path(dir.path())).unwrap();
        assert!(load_record(dir.path()).is_err());
    }
}
