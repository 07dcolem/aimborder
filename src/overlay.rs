//! Visibility edges for the Hyprland-only extras.
//!
//! The daemon builds one [`BorderWatch`] when this process is in a Hyprland
//! session. Every other desktop leaves it unbuilt, so none of this runs.
//! Hiding the border does not leave fullscreen: the game window stays as it is.

use std::collections::HashSet;
use std::path::Path;

use crate::config::AutoRule;
use crate::error::Result;
use crate::games::{self, FullscreenPlan};
use crate::hyprland::{HyprMonitor, HyprWindow};
use crate::resize_guard::{ResizeHold, ResizeIo};

/// Delayed fullscreen attempts after the one made as the border appears.
pub const FULLSCREEN_RETRIES: u8 = 5;

pub struct BorderWatch {
    resize: ResizeHold,
    handled: HashSet<String>,
    retries_left: u8,
    mapped: bool,
}

impl BorderWatch {
    pub fn new(instance: impl Into<String>) -> Self {
        Self {
            resize: ResizeHold::new(instance),
            handled: HashSet::new(),
            retries_left: 0,
            mapped: false,
        }
    }

    pub fn is_mapped(&self) -> bool {
        self.mapped
    }

    /// `state_dir` is required before the resize setting may change. Without
    /// it, the call still tracks visibility for fullscreen and the hint.
    /// A second call with the same visibility does not save `false` over the
    /// original value.
    pub fn sync(
        &mut self,
        shown: bool,
        io: &mut dyn ResizeIo,
        state_dir: Option<&Path>,
    ) -> Result<bool> {
        if shown == self.mapped {
            return Ok(false);
        }
        let resize_result = if let Some(state_dir) = state_dir {
            if shown {
                self.resize.on_shown(io, state_dir)
            } else {
                self.resize.on_hidden(io, state_dir)
            }
        } else {
            Ok(())
        };
        self.mapped = shown;
        self.handled.clear();
        self.retries_left = if shown { FULLSCREEN_RETRIES } else { 0 };
        resize_result?;
        Ok(true)
    }

    /// Exit, including a signal that never updates session visibility.
    /// A second call is a no-op once the saved value has been restored.
    pub fn force_hidden(&mut self, io: &mut dyn ResizeIo, state_dir: Option<&Path>) -> Result<()> {
        self.mapped = false;
        self.handled.clear();
        self.retries_left = 0;
        if let Some(state_dir) = state_dir {
            self.resize.on_hidden(io, state_dir)?;
        }
        Ok(())
    }

    pub fn on_reloaded(&mut self, io: &mut dyn ResizeIo, state_dir: &Path) -> Result<()> {
        if !self.mapped {
            return Ok(());
        }
        self.resize.on_reloaded(io, state_dir)
    }

    /// Address to fullscreen, if one should be set. An already-fullscreen
    /// window is remembered and not sent again.
    pub fn consider(
        &mut self,
        windows: &[HyprWindow],
        monitors: &[HyprMonitor],
        rules: &[AutoRule],
        border_monitors: &[String],
    ) -> Option<String> {
        if !self.mapped {
            return None;
        }
        match games::select_fullscreen(windows, monitors, rules, border_monitors, &self.handled) {
            Some(FullscreenPlan::Set { address }) => Some(address),
            Some(FullscreenPlan::Already { address }) => {
                self.handled.insert(address);
                None
            }
            None => None,
        }
    }

    pub fn note_set(&mut self, address: &str) {
        self.handled.insert(address.to_string());
    }

    pub fn take_retry(&mut self) -> bool {
        if !self.mapped || self.retries_left == 0 {
            return false;
        }
        self.retries_left -= 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::hyprland::{HyprMonitor, HyprWindow};

    #[derive(Default)]
    struct Fake {
        value: bool,
        fail_read: bool,
        writes: Vec<bool>,
        reads: u32,
    }

    impl ResizeIo for Fake {
        fn read_resize_on_border(&mut self) -> Result<bool> {
            self.reads += 1;
            if self.fail_read {
                return Err(Error::new("read failed"));
            }
            Ok(self.value)
        }

        fn set_resize_on_border(&mut self, enabled: bool) -> Result<()> {
            self.value = enabled;
            self.writes.push(enabled);
            Ok(())
        }
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn edp() -> Vec<HyprMonitor> {
        vec![HyprMonitor {
            id: 0,
            name: "eDP-2".into(),
            x: 960,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
        }]
    }

    fn game(address: &str, class: &str, focus: i64) -> HyprWindow {
        HyprWindow {
            address: address.into(),
            class: class.into(),
            title: String::new(),
            xwayland: true,
            fullscreen: 0,
            tags: Vec::new(),
            mapped: true,
            hidden: false,
            monitor_id: 0,
            at_x: 960,
            at_y: 0,
            size_w: 1920,
            size_h: 1080,
            focus_history: focus,
            pid: None,
        }
    }

    #[test]
    fn show_hide_calibration_delay_and_quit_follow_visibility() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut watch = BorderWatch::new("instance-1");

        // A delayed show is still hidden, so the setting stays.
        assert!(!watch.sync(false, &mut io, Some(dir.path())).unwrap());
        assert!(io.writes.is_empty());

        watch.sync(true, &mut io, Some(dir.path())).unwrap();
        assert_eq!(io.writes, vec![false]);
        // A preset or profile change while it stays visible does not save false.
        assert!(!watch.sync(true, &mut io, Some(dir.path())).unwrap());
        assert_eq!(io.writes, vec![false]);

        // Calibration hides, then shows again.
        watch.sync(false, &mut io, Some(dir.path())).unwrap();
        assert!(io.value);
        watch.sync(true, &mut io, Some(dir.path())).unwrap();
        assert!(!io.value);

        watch.force_hidden(&mut io, Some(dir.path())).unwrap();
        assert!(io.value);
        let writes = io.writes.len();
        watch.force_hidden(&mut io, Some(dir.path())).unwrap();
        assert_eq!(io.writes.len(), writes);
    }

    #[test]
    fn no_state_directory_does_not_read_or_write_the_setting() {
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut watch = BorderWatch::new("instance-1");
        watch.sync(true, &mut io, None).unwrap();
        watch.sync(false, &mut io, None).unwrap();
        assert_eq!(io.reads, 0);
        assert!(io.writes.is_empty());
        assert!(io.value);
    }

    #[test]
    fn a_failed_read_does_not_change_the_setting_or_restore_later() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            fail_read: true,
            ..Fake::default()
        };
        let mut watch = BorderWatch::new("instance-1");
        assert!(watch.sync(true, &mut io, Some(dir.path())).is_err());
        assert!(io.writes.is_empty());
        io.fail_read = false;
        watch.sync(false, &mut io, Some(dir.path())).unwrap();
        assert!(io.writes.is_empty());
        assert!(io.value);
    }

    #[test]
    fn fullscreen_is_sent_once_and_only_while_the_border_is_shown() {
        let mut watch = BorderWatch::new("instance-1");
        let windows = vec![game("0xabc", "steam_app_0", 0)];
        let monitors = edp();
        let names = vec!["eDP-2".to_string()];
        assert!(watch.consider(&windows, &monitors, &[], &names).is_none());

        let dir = dir();
        let mut io = Fake {
            value: false,
            ..Fake::default()
        };
        watch.sync(true, &mut io, Some(dir.path())).unwrap();
        let address = watch
            .consider(&windows, &monitors, &[], &names)
            .expect("game");
        assert_eq!(address, "0xabc");
        watch.note_set(&address);
        assert!(watch.consider(&windows, &monitors, &[], &names).is_none());

        assert!(watch.take_retry());
        assert!(watch.take_retry());
        watch.sync(false, &mut io, Some(dir.path())).unwrap();
        assert!(!watch.take_retry());
        assert!(watch.consider(&windows, &monitors, &[], &names).is_none());
    }

    #[test]
    fn reload_while_hidden_does_not_touch_the_setting() {
        let dir = dir();
        let mut io = Fake {
            value: true,
            ..Fake::default()
        };
        let mut watch = BorderWatch::new("instance-1");
        watch.on_reloaded(&mut io, dir.path()).unwrap();
        assert_eq!(io.reads, 0);
        assert!(io.writes.is_empty());
    }
}
