//! Choose one Hyprland window to fullscreen while the border is shown.
//!
//! The decision is pure. The daemon sends the Hyprland command; this module
//! never opens a socket. On any other desktop there is nothing to decide.

use std::collections::HashSet;

use crate::config::AutoRule;
use crate::hyprland::{valid_window_address, HyprMonitor, HyprWindow};
use crate::rules::{rule_matches, ObservedWindow};

/// Real fullscreen in Hyprland 0.57 (`FSMODE_FULLSCREEN`). Maximized is 1.
pub const FULLSCREEN_MODE: i64 = 2;

/// A window covers a monitor when each side is at least this fraction of it.
const COVER_NUMER: i32 = 9;
const COVER_DENOM: i32 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullscreenPlan {
    /// Send an explicit set. Never a toggle.
    Set { address: String },
    /// Already real-fullscreen. Remember it and do not send anything.
    Already { address: String },
}

pub fn select_fullscreen(
    windows: &[HyprWindow],
    monitors: &[HyprMonitor],
    rules: &[AutoRule],
    border_monitors: &[String],
    handled: &HashSet<String>,
) -> Option<FullscreenPlan> {
    let border: Vec<&HyprMonitor> = monitors
        .iter()
        .filter(|monitor| border_monitors.iter().any(|name| name == &monitor.name))
        .collect();
    if border.is_empty() {
        return None;
    }
    let on_border: Vec<&HyprWindow> = windows
        .iter()
        .filter(|window| window_on_border(window, &border))
        .collect();

    if let Some(focused) = windows.iter().find(|window| {
        window.focus_history == 0
            && window.mapped
            && !window.hidden
            && valid_window_address(&window.address)
    }) {
        // A focused window decides the outcome. An unrelated app, a window on
        // another monitor, or one we already handled means we leave every
        // other window alone.
        if !window_on_border(focused, &border)
            || handled.contains(&focused.address)
            || !qualifies(focused, rules, &border)
        {
            return None;
        }
        return Some(plan_for(focused));
    }

    on_border
        .into_iter()
        .filter(|window| qualifies_known(window, rules) && !handled.contains(&window.address))
        .min_by_key(|window| window.focus_history)
        .map(plan_for)
}

fn plan_for(window: &HyprWindow) -> FullscreenPlan {
    if window.fullscreen == FULLSCREEN_MODE {
        FullscreenPlan::Already {
            address: window.address.clone(),
        }
    } else {
        FullscreenPlan::Set {
            address: window.address.clone(),
        }
    }
}

fn window_on_border(window: &HyprWindow, border: &[&HyprMonitor]) -> bool {
    window.mapped
        && !window.hidden
        && valid_window_address(&window.address)
        && border.iter().any(|monitor| monitor.id == window.monitor_id)
}

fn qualifies(window: &HyprWindow, rules: &[AutoRule], border: &[&HyprMonitor]) -> bool {
    if qualifies_known(window, rules) {
        return true;
    }
    window.xwayland && covers_a_border_monitor(window, border)
}

fn qualifies_known(window: &HyprWindow, rules: &[AutoRule]) -> bool {
    steam_app_class(&window.class)
        || window.class.eq_ignore_ascii_case("steam_proton")
        || window
            .tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case("game"))
        || rules.iter().any(|rule| {
            rule_matches(
                rule,
                &[ObservedWindow {
                    class: window.class.clone(),
                    title: window.title.clone(),
                    process: String::new(),
                    cmdline: String::new(),
                }],
                &[],
            )
        })
}

pub fn steam_app_class(class: &str) -> bool {
    const PREFIX: &str = "steam_app_";
    if class.len() < PREFIX.len() || !class[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return false;
    }
    let rest = &class[PREFIX.len()..];
    !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
}

fn covers_a_border_monitor(window: &HyprWindow, border: &[&HyprMonitor]) -> bool {
    border
        .iter()
        .any(|monitor| monitor.id == window.monitor_id && covers_monitor(window, monitor))
}

fn covers_monitor(window: &HyprWindow, monitor: &HyprMonitor) -> bool {
    if window.size_w <= 0 || window.size_h <= 0 || monitor.width <= 0 || monitor.height <= 0 {
        return false;
    }
    let center_x = window.at_x.saturating_add(window.size_w / 2);
    let center_y = window.at_y.saturating_add(window.size_h / 2);
    if center_x < monitor.x
        || center_y < monitor.y
        || center_x >= monitor.x.saturating_add(monitor.width)
        || center_y >= monitor.y.saturating_add(monitor.height)
    {
        return false;
    }
    window.size_w.saturating_mul(COVER_DENOM) >= monitor.width.saturating_mul(COVER_NUMER)
        && window.size_h.saturating_mul(COVER_DENOM) >= monitor.height.saturating_mul(COVER_NUMER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AutoRule;

    fn monitor(id: i64, name: &str, x: i32, y: i32) -> HyprMonitor {
        HyprMonitor {
            id,
            name: name.into(),
            x,
            y,
            width: 1920,
            height: 1080,
            scale: 1.0,
        }
    }

    fn window(address: &str, class: &str, focus: i64) -> HyprWindow {
        HyprWindow {
            address: address.into(),
            class: class.into(),
            title: String::new(),
            xwayland: false,
            fullscreen: 0,
            tags: Vec::new(),
            mapped: true,
            hidden: false,
            monitor_id: 0,
            at_x: 960,
            at_y: 0,
            size_w: 800,
            size_h: 600,
            focus_history: focus,
        }
    }

    fn edp() -> Vec<HyprMonitor> {
        vec![monitor(0, "eDP-2", 960, 0), monitor(1, "HDMI-A-1", 0, 1080)]
    }

    fn border(name: &str) -> Vec<String> {
        vec![name.into()]
    }

    #[test]
    fn steam_app_class_is_digits_only() {
        assert!(steam_app_class("steam_app_0"));
        assert!(steam_app_class("steam_app_12345"));
        assert!(!steam_app_class("steam_app_battlenet"));
        assert!(!steam_app_class("steam_app_"));
        assert!(!steam_app_class("steam"));
    }

    #[test]
    fn focused_steam_game_is_set_once() {
        let mut game = window("0xabc", "steam_app_0", 0);
        game.title = "THE HOUSE OF THE DEAD 2: Remake".into();
        game.xwayland = true;
        game.size_w = 1920;
        game.size_h = 1080;
        let terminal = window("0xdef", "foot", 1);
        let handled = HashSet::new();
        let plan = select_fullscreen(
            &[game.clone(), terminal],
            &edp(),
            &[],
            &border("eDP-2"),
            &handled,
        );
        assert_eq!(
            plan,
            Some(FullscreenPlan::Set {
                address: "0xabc".into()
            })
        );

        let mut handled = HashSet::new();
        handled.insert("0xabc".into());
        assert!(select_fullscreen(
            &[game, window("0x111", "steam_app_9", 2)],
            &edp(),
            &[],
            &border("eDP-2"),
            &handled
        )
        .is_none());
    }

    #[test]
    fn focused_native_app_blocks_a_game_behind_it() {
        let terminal = window("0xdef", "foot", 0);
        let mut game = window("0xabc", "steam_app_0", 1);
        game.xwayland = true;
        game.size_w = 1920;
        game.size_h = 1080;
        assert!(select_fullscreen(
            &[terminal, game],
            &edp(),
            &[],
            &border("eDP-2"),
            &HashSet::new()
        )
        .is_none());
    }

    #[test]
    fn focused_xwayland_covering_the_monitor_is_the_fallback() {
        let mut game = window("0xaaa", "wineboot", 0);
        game.xwayland = true;
        game.size_w = 1920;
        game.size_h = 1080;
        let plan = select_fullscreen(&[game], &edp(), &[], &border("eDP-2"), &HashSet::new());
        assert_eq!(
            plan,
            Some(FullscreenPlan::Set {
                address: "0xaaa".into()
            })
        );
    }

    #[test]
    fn small_xwayland_dialog_is_not_fullscreened() {
        let mut dialog = window("0xaaa", "wine", 0);
        dialog.xwayland = true;
        dialog.size_w = 640;
        dialog.size_h = 480;
        assert!(
            select_fullscreen(&[dialog], &edp(), &[], &border("eDP-2"), &HashSet::new()).is_none()
        );
    }

    #[test]
    fn already_fullscreen_is_remembered_not_toggled() {
        let mut game = window("0xabc", "steam_proton", 0);
        game.fullscreen = FULLSCREEN_MODE;
        assert_eq!(
            select_fullscreen(&[game], &edp(), &[], &border("eDP-2"), &HashSet::new()),
            Some(FullscreenPlan::Already {
                address: "0xabc".into()
            })
        );
    }

    #[test]
    fn game_tag_and_auto_rule_match_without_stealing_other_monitors() {
        let mut tagged = window("0xaaa", "Game.exe", 0);
        tagged.tags = vec!["game".into()];
        assert!(matches!(
            select_fullscreen(&[tagged], &edp(), &[], &border("eDP-2"), &HashSet::new()),
            Some(FullscreenPlan::Set { .. })
        ));

        let mut ruled = window("0xbbb", "retroarch", 0);
        ruled.title = "RetroArch".into();
        let rule = AutoRule {
            name: "RetroArch".into(),
            window_class: Some("retroarch".into()),
            window_title: None,
            process: None,
            profile: None,
            preset: None,
            delay_ms: None,
        };
        assert!(matches!(
            select_fullscreen(&[ruled], &edp(), &[rule], &border("eDP-2"), &HashSet::new()),
            Some(FullscreenPlan::Set { address }) if address == "0xbbb"
        ));

        let mut elsewhere = window("0xccc", "steam_app_5", 0);
        elsewhere.monitor_id = 1;
        elsewhere.at_x = 0;
        elsewhere.at_y = 1080;
        assert!(select_fullscreen(
            &[elsewhere, window("0xddd", "steam_app_6", 1)],
            &edp(),
            &[],
            &border("eDP-2"),
            &HashSet::new()
        )
        .is_none());
    }

    #[test]
    fn most_recent_game_when_nothing_is_focused_on_the_border() {
        let mut older = window("0x111", "steam_app_1", 4);
        older.size_w = 1920;
        older.size_h = 1080;
        let mut newer = window("0x222", "steam_app_2", 2);
        newer.size_w = 1920;
        newer.size_h = 1080;
        let hidden = {
            let mut window = window("0x333", "steam_app_3", 1);
            window.hidden = true;
            window
        };
        let plan = select_fullscreen(
            &[older, newer, hidden],
            &edp(),
            &[],
            &border("eDP-2"),
            &HashSet::new(),
        );
        assert_eq!(
            plan,
            Some(FullscreenPlan::Set {
                address: "0x222".into()
            })
        );
    }

    #[test]
    fn unmapped_and_other_monitor_windows_are_ignored() {
        let mut unmapped = window("0xabc", "steam_app_0", 0);
        unmapped.mapped = false;
        assert!(
            select_fullscreen(&[unmapped], &edp(), &[], &border("eDP-2"), &HashSet::new())
                .is_none()
        );
        assert!(
            select_fullscreen(&[], &edp(), &[], &border("HDMI-A-1"), &HashSet::new()).is_none()
        );
    }
}
