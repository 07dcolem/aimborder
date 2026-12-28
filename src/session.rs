//! Wayland-free border state. The daemon applies [`Effect`] on the compositor thread.

use std::path::PathBuf;

use log::warn;

use crate::color::Color;
use crate::config::{self, AspectMode, AutoRule, Config, MonitorTarget, Profile, Settings};
use crate::cycle::{self, CyclePos};
use crate::error::{Error, Result};
use crate::ipc::{Request, Response, SetFields, StatusReport};
use crate::limits::MAX_PNG_BYTES;
use crate::presets::{self, Preset};
use crate::rules::{first_match, ObservedProcess, ObservedWindow};

/// What the compositor thread should do after a state change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    None,
    MapNow,
    MapAfter { generation: u64, delay_ms: u64 },
    Unmap,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub effect: Effect,
    pub redraw: bool,
    pub reload_image: bool,
    pub resync: bool,
    /// Start the lightgun driver once for this auto-show transition.
    pub start_driver: bool,
    pub response: Response,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Observation {
    pub windows: Vec<ObservedWindow>,
    pub processes: Vec<ObservedProcess>,
}

#[derive(Debug, Clone)]
pub struct Session {
    config_path: PathBuf,
    config: Config,
    settings: Settings,
    active_profile: Option<String>,
    active_preset: Option<String>,
    visible: bool,
    delay_pending: bool,
    delay_generation: u64,
    shown_by_auto: bool,
    auto_matched: bool,
    matched_rule: Option<String>,
    focused_output: Option<String>,
    calibration_hold: bool,
}

struct ValidatedSet {
    primary_color: Option<Color>,
    primary_width: Option<f32>,
    outer_enabled: Option<bool>,
    outer_color: Option<Color>,
    outer_width: Option<f32>,
    aspect: Option<AspectMode>,
    sidebar_color: Option<Color>,
    image: Option<PathBuf>,
    clear_image: bool,
    monitor: Option<MonitorTarget>,
    delay_ms: Option<u64>,
    auto: Option<bool>,
    save: bool,
}

impl Session {
    pub fn new(config_path: PathBuf, config: Config) -> Self {
        let settings = config.settings.clone();
        Self {
            config_path,
            config,
            settings,
            active_profile: None,
            active_preset: None,
            visible: false,
            delay_pending: false,
            delay_generation: 0,
            shown_by_auto: false,
            auto_matched: false,
            matched_rule: None,
            focused_output: None,
            calibration_hold: false,
        }
    }

    pub fn driver_settings(&self) -> crate::config::DriverSettings {
        self.config.driver.clone()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn should_map(&self) -> bool {
        self.visible && !self.delay_pending && !self.calibration_hold
    }

    /// Hide the border for driver calibration without forgetting visibility.
    pub fn begin_calibration(&mut self) -> Outcome {
        if self.calibration_hold {
            return self.fail("calibration is already running");
        }
        self.calibration_hold = true;
        self.delay_pending = false;
        self.delay_generation = self.delay_generation.wrapping_add(1);
        self.ok(Effect::Unmap, false, false, false)
    }

    /// Put the border back the way it was before calibration.
    pub fn end_calibration(&mut self) -> Outcome {
        if !self.calibration_hold {
            return self.ok(Effect::None, false, false, false);
        }
        self.calibration_hold = false;
        if self.visible {
            self.delay_pending = false;
            self.ok(Effect::MapNow, false, false, true)
        } else {
            self.ok(Effect::Unmap, false, false, false)
        }
    }

    pub fn focused_output(&self) -> Option<&str> {
        self.focused_output.as_deref()
    }

    pub fn set_focused_output(&mut self, name: Option<String>) -> bool {
        if self.focused_output == name {
            return false;
        }
        self.focused_output = name;
        true
    }

    pub fn auto_enabled(&self) -> bool {
        self.config.auto.enabled
    }

    pub fn poll_interval_ms(&self) -> u64 {
        self.config.auto.poll_interval_ms
    }

    pub fn has_process_rules(&self) -> bool {
        self.config
            .auto
            .rules
            .iter()
            .any(|rule| rule.process.is_some())
    }

    /// Rules identify a game window even when auto-show itself is off.
    pub fn auto_rules(&self) -> &[AutoRule] {
        &self.config.auto.rules
    }

    pub fn status_report(&self, running: bool) -> StatusReport {
        StatusReport {
            running,
            visible: self.visible,
            aspect: self.settings.aspect.as_str().to_string(),
            preset: self.active_preset.clone(),
            profile: self.active_profile.clone(),
            monitor: self.settings.monitor.as_config_string(),
            primary_color: self.settings.primary_color.to_hex(),
            primary_width: width_json(self.settings.primary_width_percent),
            outer_enabled: self.settings.outer_enabled,
            outer_color: self.settings.outer_color.to_hex(),
            outer_width: width_json(self.settings.outer_width_percent),
            image_path: self
                .settings
                .image_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            auto_enabled: self.config.auto.enabled,
            auto_matched: self.auto_matched,
            presets: presets::names(),
            profiles: self.config.profile_names(),
            driver: None,
        }
    }

    pub fn handle(&mut self, request: Request) -> Outcome {
        match request {
            Request::Show => self.show_user(),
            Request::Hide => self.hide_user(),
            Request::Toggle => {
                if self.visible {
                    self.hide_user()
                } else {
                    self.show_user()
                }
            }
            Request::Cycle => self.cycle(),
            Request::Preset { name } => self.apply_preset_command(&name),
            Request::Profile { name } => self.apply_profile_command(&name),
            Request::Set {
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
            } => self.apply_set(&SetFields {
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
            }),
            Request::Status => self.ok(Effect::None, false, false, false),
            Request::Reload => self.reload(),
            Request::Quit => {
                let _ = self.mark_hidden();
                self.ok(Effect::Quit, false, false, false)
            }
            Request::DriverAutostart { enabled } => self.set_driver_autostart(enabled),
            Request::DriverStart
            | Request::DriverStop
            | Request::DriverCalibrate
            | Request::DriverRecoil { .. }
            | Request::DriverRecoilP2 { .. } => {
                self.fail("the daemon did not handle the driver command")
            }
        }
    }

    pub fn on_delay_elapsed(&mut self, generation: u64) -> Outcome {
        if self.calibration_hold
            || !self.delay_pending
            || !self.visible
            || generation != self.delay_generation
        {
            return self.ok(Effect::None, false, false, false);
        }
        self.delay_pending = false;
        self.ok(Effect::MapNow, false, false, true)
    }

    pub fn on_observation(&mut self, obs: &Observation) -> Outcome {
        if self.calibration_hold || !self.config.auto.enabled {
            return self.ok(Effect::None, false, false, false);
        }
        let matched = first_match(&self.config.auto.rules, &obs.windows, &obs.processes).cloned();
        match matched {
            Some(rule) => {
                if self.auto_matched && self.matched_rule.as_deref() == Some(rule.name.as_str()) {
                    return self.ok(Effect::None, false, false, false);
                }
                let can_take = self.shown_by_auto || !self.visible || !self.auto_matched;
                if !can_take {
                    return self.ok(Effect::None, false, false, false);
                }
                self.apply_auto_rule(&rule)
            }
            None => self.clear_auto_match(),
        }
    }

    fn show_user(&mut self) -> Outcome {
        self.shown_by_auto = false;
        let delay = self.settings.start_delay_ms;
        let effect = self.begin_show(delay);
        self.ok(effect, false, false, true)
    }

    fn hide_user(&mut self) -> Outcome {
        self.shown_by_auto = false;
        let effect = self.mark_hidden();
        self.ok(effect, false, false, false)
    }

    fn cycle(&mut self) -> Outcome {
        self.shown_by_auto = false;
        match cycle::next(cycle::position(self.visible, self.settings.aspect)) {
            CyclePos::Off => {
                let effect = self.mark_hidden();
                self.ok(effect, false, false, false)
            }
            CyclePos::SixteenNine => {
                self.store_aspect(AspectMode::SixteenNine);
                let delay = self.settings.start_delay_ms;
                let effect = self.begin_show(delay);
                self.ok(effect, false, false, true)
            }
            CyclePos::FourThree => {
                self.store_aspect(AspectMode::FourThree);
                let delay = self.settings.start_delay_ms;
                let effect = self.begin_show(delay);
                self.ok(effect, false, false, true)
            }
        }
    }

    fn apply_preset_command(&mut self, name: &str) -> Outcome {
        let preset = match presets::find(name) {
            Ok(preset) => preset,
            Err(err) => return self.fail(err.to_string()),
        };
        let preset_name = preset.name.to_string();
        self.active_preset = Some(preset_name);
        self.shown_by_auto = false;
        self.recompute();
        let delay = self.settings.start_delay_ms;
        let effect = self.begin_show(delay);
        self.ok(effect, false, false, true)
    }

    fn apply_profile_command(&mut self, name: &str) -> Outcome {
        if let Err(err) = self.config.resolve_profile(name) {
            return self.fail(err.to_string());
        }
        self.active_preset = None;
        self.shown_by_auto = false;
        if name.eq_ignore_ascii_case("default") {
            self.active_profile = None;
        } else {
            self.active_profile = Some(name.to_string());
        }
        let (image_changed, monitor_changed) = self.recompute();
        let redraw = self.should_map();
        self.ok(
            Effect::None,
            redraw,
            image_changed,
            monitor_changed || redraw,
        )
    }

    fn apply_set(&mut self, fields: &SetFields) -> Outcome {
        let validated = match validate_set(fields) {
            Ok(validated) => validated,
            Err(err) => return self.fail(err.to_string()),
        };
        let before_image = self.settings.image_path.clone();
        let before_monitor = self.settings.monitor.clone();
        let mut trial = self.clone();
        if validated.touches_preset() {
            trial.active_preset = None;
        }
        trial.write_set(&validated);
        if validated.save {
            if let Err(err) = config::save_config(&trial.config_path, &trial.config) {
                return self.fail(err.to_string());
            }
        }
        trial.recompute();
        let reload_image = before_image != trial.settings.image_path
            || validated.image.is_some()
            || validated.clear_image;
        let monitor_changed = before_monitor != trial.settings.monitor;
        *self = trial;
        let redraw = self.should_map();
        self.ok(
            Effect::None,
            redraw,
            reload_image,
            monitor_changed || redraw,
        )
    }

    /// Update the in-memory auto-start flag without rebuilding the border.
    fn set_driver_autostart(&mut self, enabled: bool) -> Outcome {
        self.config.driver.autostart = enabled;
        self.ok(Effect::None, false, false, false)
    }

    fn reload(&mut self) -> Outcome {
        let loaded = match config::load_config(&self.config_path) {
            Ok(config) => config,
            Err(err) => return self.fail(err.to_string()),
        };
        self.config = loaded;
        if let Some(name) = self.active_profile.clone() {
            if !self.config.profiles.contains_key(&name) {
                warn!(
                    "profile {name:?} disappeared from {}; returning to the base config",
                    self.config_path.display()
                );
                self.active_profile = None;
            }
        }
        if let Some(name) = self.active_preset.clone() {
            if presets::find(&name).is_err() {
                self.active_preset = None;
            }
        }
        let _ = self.recompute();
        let redraw = self.should_map();
        self.ok(Effect::None, redraw, true, true)
    }

    fn apply_auto_rule(&mut self, rule: &AutoRule) -> Outcome {
        if let Some(profile) = rule.profile.as_deref() {
            if profile.eq_ignore_ascii_case("default") {
                self.active_profile = None;
            } else if self.config.profiles.contains_key(profile) {
                self.active_profile = Some(profile.to_string());
            } else {
                warn!("auto rule {:?}: unknown profile {profile}", rule.name);
            }
        }
        if let Some(preset) = rule.preset.as_deref() {
            match presets::find(preset) {
                Ok(preset) => self.active_preset = Some(preset.name.to_string()),
                Err(err) => warn!("auto rule {:?}: {err}", rule.name),
            }
        }
        let (image_changed, _) = self.recompute();
        self.shown_by_auto = true;
        self.auto_matched = true;
        self.matched_rule = Some(rule.name.clone());
        let delay = rule.delay_ms.unwrap_or(self.settings.start_delay_ms);
        let effect = self.begin_show(delay);
        let mut outcome = self.ok(effect, false, image_changed, true);
        outcome.start_driver = self.config.driver.autostart;
        outcome
    }

    fn clear_auto_match(&mut self) -> Outcome {
        if !self.auto_matched {
            return self.ok(Effect::None, false, false, false);
        }
        self.auto_matched = false;
        self.matched_rule = None;
        if self.shown_by_auto {
            let effect = self.mark_hidden();
            return self.ok(effect, false, false, false);
        }
        self.ok(Effect::None, false, false, false)
    }

    fn write_set(&mut self, validated: &ValidatedSet) {
        if let Some(enabled) = validated.auto {
            self.config.auto.enabled = enabled;
        }
        if let Some(name) = self.active_profile.clone() {
            if let Some(profile) = self.config.profiles.get_mut(&name) {
                write_profile(profile, validated);
                return;
            }
        }
        write_settings(&mut self.config.settings, validated);
    }

    fn store_aspect(&mut self, aspect: AspectMode) {
        if let Some(name) = self.active_profile.clone() {
            if let Some(profile) = self.config.profiles.get_mut(&name) {
                profile.aspect = Some(aspect);
                self.recompute();
                return;
            }
        }
        self.config.settings.aspect = aspect;
        self.recompute();
    }

    /// Returns `(image_changed, monitor_changed)` compared with the previous live settings.
    fn recompute(&mut self) -> (bool, bool) {
        let previous_image = self.settings.image_path.clone();
        let previous_monitor = self.settings.monitor.clone();
        let mut settings = if let Some(name) = &self.active_profile {
            self.config
                .resolve_profile(name)
                .unwrap_or_else(|_| self.config.settings.clone())
        } else {
            self.config.settings.clone()
        };
        if let Some(name) = &self.active_preset {
            if let Ok(preset) = presets::find(name) {
                overlay_preset(&mut settings, preset);
            }
        }
        self.settings = settings;
        (
            previous_image != self.settings.image_path,
            previous_monitor != self.settings.monitor,
        )
    }

    fn begin_show(&mut self, delay_ms: u64) -> Effect {
        self.visible = true;
        self.delay_generation = self.delay_generation.wrapping_add(1);
        if self.calibration_hold {
            self.delay_pending = false;
            return Effect::Unmap;
        }
        if delay_ms == 0 {
            self.delay_pending = false;
            Effect::MapNow
        } else {
            self.delay_pending = true;
            Effect::MapAfter {
                generation: self.delay_generation,
                delay_ms,
            }
        }
    }

    fn mark_hidden(&mut self) -> Effect {
        self.visible = false;
        self.delay_pending = false;
        self.shown_by_auto = false;
        self.delay_generation = self.delay_generation.wrapping_add(1);
        Effect::Unmap
    }

    fn ok(&self, effect: Effect, redraw: bool, reload_image: bool, resync: bool) -> Outcome {
        Outcome {
            effect,
            redraw,
            reload_image,
            resync,
            start_driver: false,
            response: Response::ok(self.status_report(true)),
        }
    }

    fn fail(&self, message: impl Into<String>) -> Outcome {
        Outcome {
            effect: Effect::None,
            redraw: false,
            reload_image: false,
            resync: false,
            start_driver: false,
            response: Response::fail(message),
        }
    }
}

impl ValidatedSet {
    fn touches_preset(&self) -> bool {
        self.primary_color.is_some()
            || self.primary_width.is_some()
            || self.outer_enabled.is_some()
            || self.outer_color.is_some()
            || self.outer_width.is_some()
    }
}

fn width_json(value: f32) -> f64 {
    (f64::from(value) * 10_000.0).round() / 10_000.0
}

fn overlay_preset(settings: &mut Settings, preset: &Preset) {
    settings.primary_enabled = true;
    settings.primary_color = preset.primary_color;
    settings.primary_width_percent = preset.primary_width;
    settings.outer_enabled = preset.outer_enabled;
    settings.outer_color = preset.outer_color;
    settings.outer_width_percent = preset.outer_width;
}

fn write_settings(settings: &mut Settings, validated: &ValidatedSet) {
    if let Some(color) = validated.primary_color {
        settings.primary_color = color;
    }
    if let Some(width) = validated.primary_width {
        settings.primary_width_percent = width;
    }
    if let Some(enabled) = validated.outer_enabled {
        settings.outer_enabled = enabled;
    }
    if let Some(color) = validated.outer_color {
        settings.outer_color = color;
    }
    if let Some(width) = validated.outer_width {
        settings.outer_width_percent = width;
    }
    if let Some(aspect) = validated.aspect {
        settings.aspect = aspect;
    }
    if let Some(color) = validated.sidebar_color {
        settings.sidebar_color = color;
    }
    if let Some(path) = &validated.image {
        settings.image_path = Some(path.clone());
    } else if validated.clear_image {
        settings.image_path = None;
    }
    if let Some(monitor) = &validated.monitor {
        settings.monitor = monitor.clone();
    }
    if let Some(delay) = validated.delay_ms {
        settings.start_delay_ms = delay;
    }
}

fn write_profile(profile: &mut Profile, validated: &ValidatedSet) {
    if let Some(color) = validated.primary_color {
        profile.primary_color = Some(color);
    }
    if let Some(width) = validated.primary_width {
        profile.primary_width_percent = Some(width);
    }
    if let Some(enabled) = validated.outer_enabled {
        profile.outer_enabled = Some(enabled);
    }
    if let Some(color) = validated.outer_color {
        profile.outer_color = Some(color);
    }
    if let Some(width) = validated.outer_width {
        profile.outer_width_percent = Some(width);
    }
    if let Some(aspect) = validated.aspect {
        profile.aspect = Some(aspect);
    }
    if let Some(color) = validated.sidebar_color {
        profile.sidebar_color = Some(color);
    }
    if let Some(path) = &validated.image {
        profile.image_path = Some(path.clone());
        profile.clear_image = false;
    } else if validated.clear_image {
        profile.image_path = None;
        profile.clear_image = true;
    }
    if let Some(monitor) = &validated.monitor {
        profile.monitor = Some(monitor.clone());
    }
    if let Some(delay) = validated.delay_ms {
        profile.start_delay_ms = Some(delay);
    }
}

fn validate_set(fields: &SetFields) -> Result<ValidatedSet> {
    if fields.image.is_some() && fields.clear_image {
        return Err(Error::new("pass either --image or --clear-image"));
    }
    let primary_color = map_color(fields.primary_color.as_deref())?;
    let primary_width = fields
        .primary_width
        .map(config::clamp_primary_width)
        .transpose()?;
    let outer_color = map_color(fields.outer_color.as_deref())?;
    let outer_width = fields
        .outer_width
        .map(config::clamp_outer_width)
        .transpose()?;
    let aspect = fields
        .aspect
        .as_deref()
        .map(config::parse_aspect)
        .transpose()?;
    let sidebar_color = map_color(fields.sidebar_color.as_deref())?;
    let image = match fields.image.as_deref() {
        Some(value) => Some(validate_image_path(value)?),
        None => None,
    };
    let monitor = fields
        .monitor
        .as_deref()
        .map(config::parse_monitor)
        .transpose()?;
    let delay_ms = fields.delay_ms.map(config::check_delay).transpose()?;
    let validated = ValidatedSet {
        primary_color,
        primary_width,
        outer_enabled: fields.outer_enabled,
        outer_color,
        outer_width,
        aspect,
        sidebar_color,
        image,
        clear_image: fields.clear_image,
        monitor,
        delay_ms,
        auto: fields.auto,
        save: fields.save,
    };
    let empty = !validated.touches_preset()
        && validated.aspect.is_none()
        && validated.sidebar_color.is_none()
        && validated.image.is_none()
        && !validated.clear_image
        && validated.monitor.is_none()
        && validated.delay_ms.is_none()
        && validated.auto.is_none()
        && !validated.save;
    if empty {
        return Err(Error::new("no settings were given"));
    }
    Ok(validated)
}

fn map_color(value: Option<&str>) -> Result<Option<Color>> {
    value.map(Color::parse).transpose()
}

fn validate_image_path(value: &str) -> Result<PathBuf> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 4096
        || trimmed.chars().any(|ch| ch == '\0' || ch.is_control())
    {
        return Err(Error::new("image path contains a forbidden character"));
    }
    let path = PathBuf::from(trimmed);
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|err| Error::new(format!("image {}: {err}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Error::new(format!("image {} is a symlink", path.display())));
    }
    if !meta.is_file() {
        return Err(Error::new(format!(
            "image {} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > MAX_PNG_BYTES {
        return Err(Error::new(format!(
            "image {} is {} bytes; the limit is {MAX_PNG_BYTES}",
            path.display(),
            meta.len()
        )));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AutoConfig;

    fn session_with(config: Config) -> Session {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Session::new(path, config)
    }

    fn retro_rule(preset: Option<&str>, delay: Option<u64>) -> AutoRule {
        AutoRule {
            name: "RetroArch".into(),
            window_class: Some("retroarch".into()),
            window_title: None,
            process: None,
            profile: None,
            preset: preset.map(str::to_string),
            delay_ms: delay,
        }
    }

    fn retro_obs() -> Observation {
        Observation {
            windows: vec![ObservedWindow {
                class: "com.libretro.RetroArch".into(),
                title: "RetroArch".into(),
                process: "retroarch".into(),
                cmdline: "retroarch".into(),
            }],
            processes: Vec::new(),
        }
    }

    #[test]
    fn cycle_walks_off_sixteen_four_off() {
        let mut session = session_with(Config::default());
        let first = session.handle(Request::Cycle);
        assert!(matches!(first.effect, Effect::MapNow));
        assert!(session.status_report(true).visible);
        assert_eq!(session.settings().aspect, AspectMode::SixteenNine);

        session.handle(Request::Cycle);
        assert_eq!(session.settings().aspect, AspectMode::FourThree);
        assert!(session.status_report(true).visible);

        let third = session.handle(Request::Cycle);
        assert!(matches!(third.effect, Effect::Unmap));
        assert!(!session.status_report(true).visible);

        session.handle(Request::Cycle);
        assert_eq!(session.settings().aspect, AspectMode::SixteenNine);
        assert!(session.should_map());
    }

    #[test]
    fn hidden_four_three_cycles_to_sixteen_nine() {
        let mut config = Config::default();
        config.settings.aspect = AspectMode::FourThree;
        let mut session = session_with(config);
        session.handle(Request::Cycle);
        assert_eq!(session.settings().aspect, AspectMode::SixteenNine);
        assert!(session.status_report(true).visible);
    }

    #[test]
    fn delay_is_cancelled_when_hidden() {
        let mut config = Config::default();
        config.settings.start_delay_ms = 1_500;
        let mut session = session_with(config);
        let shown = session.handle(Request::Show);
        let Effect::MapAfter {
            generation,
            delay_ms,
        } = shown.effect
        else {
            panic!("expected a delayed map, got {:?}", shown.effect);
        };
        assert_eq!(delay_ms, 1_500);
        assert!(session.status_report(true).visible);
        assert!(!session.should_map());

        let hidden = session.handle(Request::Hide);
        assert!(matches!(hidden.effect, Effect::Unmap));
        assert!(!session.status_report(true).visible);

        let late = session.on_delay_elapsed(generation);
        assert!(matches!(late.effect, Effect::None));
        assert!(!session.should_map());
    }

    #[test]
    fn delay_elapsed_maps() {
        let mut config = Config::default();
        config.settings.start_delay_ms = 40;
        let mut session = session_with(config);
        let shown = session.handle(Request::Show);
        let Effect::MapAfter { generation, .. } = shown.effect else {
            panic!("expected delay");
        };
        let ready = session.on_delay_elapsed(generation);
        assert!(matches!(ready.effect, Effect::MapNow));
        assert!(session.should_map());
    }

    #[test]
    fn auto_show_hide_does_not_fight_a_manual_hide() {
        let config = Config {
            auto: AutoConfig {
                enabled: true,
                poll_interval_ms: 1000,
                rules: vec![retro_rule(Some("blue"), Some(500))],
            },
            ..Config::default()
        };
        let mut session = session_with(config);
        let shown = session.on_observation(&retro_obs());
        assert!(matches!(
            shown.effect,
            Effect::MapAfter { delay_ms: 500, .. }
        ));
        let status = session.status_report(true);
        assert!(status.visible);
        assert!(status.auto_matched);
        assert_eq!(status.preset.as_deref(), Some("blue"));
        assert_eq!(session.settings().primary_color.to_hex(), "#00FFFF");

        let again = session.on_observation(&retro_obs());
        assert!(matches!(again.effect, Effect::None));

        session.handle(Request::Hide);
        assert!(!session.status_report(true).visible);
        let still = session.on_observation(&retro_obs());
        assert!(matches!(still.effect, Effect::None));
        assert!(!session.status_report(true).visible);

        let cleared = session.on_observation(&Observation::default());
        assert!(!session.status_report(true).auto_matched);
        assert!(matches!(cleared.effect, Effect::None) || matches!(cleared.effect, Effect::Unmap));

        let returned = session.on_observation(&retro_obs());
        assert!(session.status_report(true).visible);
        assert!(matches!(returned.effect, Effect::MapAfter { .. }));
    }

    #[test]
    fn auto_hide_only_when_auto_showed_the_border() {
        let mut config = Config::default();
        config.auto.enabled = true;
        config.auto.rules.push(retro_rule(None, None));
        let mut session = session_with(config);
        session.on_observation(&retro_obs());
        assert!(session.status_report(true).visible);
        let hidden = session.on_observation(&Observation::default());
        assert!(matches!(hidden.effect, Effect::Unmap));
        assert!(!session.status_report(true).visible);

        session.handle(Request::Show);
        assert!(session.status_report(true).visible);
        let idle = session.on_observation(&Observation::default());
        assert!(matches!(idle.effect, Effect::None));
        assert!(session.status_report(true).visible);
    }

    #[test]
    fn unknown_auto_preset_still_shows() {
        let mut config = Config::default();
        config.auto.enabled = true;
        config
            .auto
            .rules
            .push(retro_rule(Some("no-such-preset"), None));
        let mut session = session_with(config);
        let shown = session.on_observation(&retro_obs());
        assert!(matches!(shown.effect, Effect::MapNow));
        assert!(session.status_report(true).preset.is_none());
        assert_eq!(session.settings().primary_color.to_hex(), "#FFFFFF");
    }

    #[test]
    fn preset_profile_and_set_round_trip() {
        let mut config = Config::default();
        config.profiles.insert(
            "night".into(),
            Profile {
                primary_color: Some(Color::parse("#B0B0B0").unwrap()),
                aspect: Some(AspectMode::FourThree),
                ..Profile::default()
            },
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aimborder").join("config.toml");
        let mut session = Session::new(path.clone(), config);

        let missing = session.handle(Request::Preset {
            name: "nope".into(),
        });
        assert!(!missing.response.ok);

        let preset = session.handle(Request::Preset {
            name: "thin-no-outer".into(),
        });
        assert!(preset.response.ok);
        assert!(session.status_report(true).visible);
        assert!(!session.settings().outer_enabled);
        assert_eq!(session.settings().primary_width_percent, 1.2);

        let profile = session.handle(Request::Profile {
            name: "night".into(),
        });
        assert!(profile.response.ok);
        assert_eq!(
            session.status_report(true).profile.as_deref(),
            Some("night")
        );
        assert!(session.status_report(true).preset.is_none());
        assert_eq!(session.settings().primary_color.to_hex(), "#B0B0B0");
        assert_eq!(session.settings().aspect, AspectMode::FourThree);

        session.handle(Request::Profile {
            name: "default".into(),
        });
        assert!(session.status_report(true).profile.is_none());
        assert_eq!(session.settings().primary_color.to_hex(), "#FFFFFF");

        let bad = session.handle(Request::Set {
            primary_color: Some("red".into()),
            primary_width: None,
            outer_enabled: None,
            outer_color: None,
            outer_width: None,
            aspect: None,
            sidebar_color: None,
            image: None,
            clear_image: false,
            monitor: None,
            delay_ms: None,
            auto: None,
            save: false,
        });
        assert!(!bad.response.ok);
        assert_eq!(session.settings().primary_color.to_hex(), "#FFFFFF");

        let updated = session.handle(Request::Set {
            primary_color: Some("#112233".into()),
            primary_width: Some(100.0),
            outer_enabled: Some(false),
            outer_color: None,
            outer_width: None,
            aspect: Some("4:3".into()),
            sidebar_color: None,
            image: None,
            clear_image: false,
            monitor: Some("DP-1".into()),
            delay_ms: None,
            auto: Some(true),
            save: true,
        });
        assert!(updated.response.ok, "{:?}", updated.response.error);
        assert_eq!(session.settings().primary_color.to_hex(), "#112233");
        assert_eq!(session.settings().primary_width_percent, 25.0);
        assert!(!session.settings().outer_enabled);
        assert_eq!(session.settings().aspect, AspectMode::FourThree);
        assert_eq!(
            session.settings().monitor,
            MonitorTarget::Name("DP-1".into())
        );
        assert!(session.auto_enabled());
        let loaded = config::load_config(&path).unwrap();
        assert_eq!(loaded.settings.primary_color.to_hex(), "#112233");
        assert_eq!(loaded.settings.primary_width_percent, 25.0);
        assert!(loaded.auto.enabled);
    }

    #[test]
    fn set_while_profile_is_active_saves_the_override() {
        let mut config = Config::default();
        config.profiles.insert("night".into(), Profile::default());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut session = Session::new(path.clone(), config);
        session.handle(Request::Profile {
            name: "night".into(),
        });
        let updated = session.handle(Request::Set {
            primary_color: None,
            primary_width: Some(1.5),
            outer_enabled: None,
            outer_color: None,
            outer_width: None,
            aspect: None,
            sidebar_color: Some("#00000000".into()),
            image: None,
            clear_image: false,
            monitor: None,
            delay_ms: Some(25),
            auto: None,
            save: true,
        });
        assert!(updated.response.ok, "{:?}", updated.response.error);
        assert_eq!(session.settings().primary_width_percent, 1.5);
        assert_eq!(session.settings().sidebar_color.to_hex(), "#00000000");
        let loaded = config::load_config(&path).unwrap();
        let night = loaded.resolve_profile("night").unwrap();
        assert_eq!(night.primary_width_percent, 1.5);
        assert_eq!(night.sidebar_color.to_hex(), "#00000000");
        assert_eq!(night.start_delay_ms, 25);
        assert_eq!(loaded.settings.primary_width_percent, 2.0);
    }

    #[test]
    fn offline_status_does_not_claim_to_be_running() {
        let session = session_with(Config::default());
        let status = session.status_report(false);
        assert!(!status.running);
        assert!(!status.visible);
        assert_eq!(status.aspect, "16:9");
        assert_eq!(status.presets.len(), 6);
        assert!(status.driver.is_none());
    }

    #[test]
    fn auto_show_requests_the_driver_once() {
        let mut config = Config::default();
        config.auto.enabled = true;
        config.auto.rules.push(retro_rule(None, None));
        config.driver.autostart = true;
        let mut session = session_with(config);
        let first = session.on_observation(&retro_obs());
        assert!(matches!(first.effect, Effect::MapNow));
        assert!(first.start_driver);
        let second = session.on_observation(&retro_obs());
        assert!(!second.start_driver);
        assert!(matches!(second.effect, Effect::None));
    }

    #[test]
    fn auto_show_without_autostart_leaves_the_driver_alone() {
        let mut config = Config::default();
        config.auto.enabled = true;
        config.auto.rules.push(retro_rule(None, None));
        let mut session = session_with(config);
        let first = session.on_observation(&retro_obs());
        assert!(matches!(first.effect, Effect::MapNow));
        assert!(!first.start_driver);
    }

    #[test]
    fn calibration_hides_the_border_and_restores_it() {
        let mut config = Config::default();
        config.auto.enabled = true;
        config.auto.rules.push(retro_rule(None, None));
        config.driver.autostart = true;
        let mut session = session_with(config);
        session.handle(Request::Show);
        let aspect = session.settings().aspect;
        assert!(session.should_map());
        let held = session.begin_calibration();
        assert!(matches!(held.effect, Effect::Unmap));
        assert!(!session.should_map());
        assert_eq!(session.settings().aspect, aspect);
        let during = session.on_observation(&retro_obs());
        assert!(!during.start_driver);
        assert!(matches!(during.effect, Effect::None));
        assert!(!session.should_map());
        let shown = session.handle(Request::Show);
        assert!(matches!(shown.effect, Effect::Unmap));
        assert!(!session.should_map());
        let end = session.end_calibration();
        assert!(matches!(end.effect, Effect::MapNow));
        assert!(session.should_map());
        assert_eq!(session.settings().aspect, aspect);
    }

    #[test]
    fn hide_during_calibration_stays_hidden() {
        let mut session = session_with(Config::default());
        session.handle(Request::Show);
        session.begin_calibration();
        session.handle(Request::Hide);
        let end = session.end_calibration();
        assert!(matches!(end.effect, Effect::Unmap));
        assert!(!session.should_map());
    }

    #[test]
    fn driver_autostart_keeps_unsaved_border_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut config = Config::default();
        config.driver.path = Some("lightgun-folder".into());
        config.profiles.insert("night".into(), Profile::default());
        config::save_config(&path, &config).unwrap();
        let mut session = Session::new(path, config);
        session.handle(Request::Profile {
            name: "night".into(),
        });
        let updated = session.handle(Request::Set {
            primary_color: None,
            primary_width: Some(4.5),
            outer_enabled: Some(false),
            outer_color: None,
            outer_width: Some(1.0),
            aspect: Some("4:3".into()),
            sidebar_color: None,
            image: None,
            clear_image: false,
            monitor: None,
            delay_ms: None,
            auto: Some(true),
            save: false,
        });
        assert!(updated.response.ok, "{:?}", updated.response.error);
        assert!(!session.status_report(true).visible);

        let enabled = session.handle(Request::DriverAutostart { enabled: true });
        assert!(enabled.response.ok, "{:?}", enabled.response.error);
        assert!(matches!(enabled.effect, Effect::None));
        assert!(!enabled.redraw);
        assert!(!enabled.reload_image);
        assert!(!enabled.resync);
        assert!(!enabled.start_driver);
        assert!(session.driver_settings().autostart);
        assert_eq!(
            session.driver_settings().path.as_deref(),
            Some("lightgun-folder")
        );
        assert_eq!(session.settings().aspect, AspectMode::FourThree);
        assert_eq!(session.settings().primary_width_percent, 4.5);
        assert_eq!(session.settings().outer_width_percent, 1.0);
        assert!(!session.settings().outer_enabled);
        assert!(session.auto_enabled());
        assert!(!session.status_report(true).visible);
        assert_eq!(
            session.status_report(true).profile.as_deref(),
            Some("night")
        );
        let reported = enabled.response.status.unwrap();
        assert_eq!(reported.aspect, "4:3");
        assert!(!reported.visible);
        assert!(reported.auto_enabled);
        assert_eq!(reported.primary_width, 4.5);

        session.handle(Request::Show);
        assert!(session.should_map());
        session.begin_calibration();
        let during = session.handle(Request::DriverAutostart { enabled: false });
        assert!(matches!(during.effect, Effect::None));
        assert!(!during.redraw && !during.resync);
        assert!(!session.driver_settings().autostart);
        assert!(!session.should_map());
        assert!(session.status_report(true).visible);
        assert_eq!(session.settings().aspect, AspectMode::FourThree);
        assert!(session.auto_enabled());
        let restored = session.end_calibration();
        assert!(matches!(restored.effect, Effect::MapNow));
        assert!(session.should_map());
        assert_eq!(session.settings().primary_width_percent, 4.5);
        session.handle(Request::DriverAutostart { enabled: true });
        assert!(session.driver_settings().autostart);
        assert_eq!(session.settings().aspect, AspectMode::FourThree);

        let reloaded = session.handle(Request::Reload);
        assert!(reloaded.response.ok, "{:?}", reloaded.response.error);
        assert!(session.status_report(true).visible);
        assert_eq!(session.settings().aspect, AspectMode::SixteenNine);
        assert_eq!(session.settings().primary_width_percent, 2.0);
        assert_eq!(session.settings().outer_width_percent, 3.0);
        assert!(session.settings().outer_enabled);
        assert!(!session.auto_enabled());
        assert!(!session.driver_settings().autostart);
        assert_eq!(
            session.driver_settings().path.as_deref(),
            Some("lightgun-folder")
        );
    }
}
