//! `~/.config/aimborder/config.toml` and named profiles.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::color::Color;
use crate::error::{Error, Result};
use crate::fsutil::{self};
use crate::limits::{
    MAX_CONFIG_BYTES, MAX_DELAY_MS, MAX_NAME_LEN, MAX_POLL_MS, MAX_PROFILES, MAX_RULES,
    MIN_POLL_MS, OUTER_WIDTH_MAX, OUTER_WIDTH_MIN, PRIMARY_WIDTH_MAX, PRIMARY_WIDTH_MIN,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectMode {
    SixteenNine,
    FourThree,
}

impl AspectMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SixteenNine => "16:9",
            Self::FourThree => "4:3",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorTarget {
    Focused,
    All,
    Name(String),
}

impl MonitorTarget {
    pub fn as_config_string(&self) -> String {
        match self {
            Self::Focused => "focused".to_string(),
            Self::All => "all".to_string(),
            Self::Name(name) => name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub primary_enabled: bool,
    pub primary_color: Color,
    pub primary_width_percent: f32,
    pub outer_enabled: bool,
    pub outer_color: Color,
    pub outer_width_percent: f32,
    pub aspect: AspectMode,
    pub sidebar_color: Color,
    pub image_path: Option<PathBuf>,
    pub monitor: MonitorTarget,
    pub start_delay_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            primary_enabled: true,
            primary_color: Color::rgb(255, 255, 255),
            primary_width_percent: 2.0,
            outer_enabled: true,
            outer_color: Color::rgb(0, 0, 0),
            outer_width_percent: 3.0,
            aspect: AspectMode::SixteenNine,
            sidebar_color: Color::rgb(0, 0, 0),
            image_path: None,
            monitor: MonitorTarget::Focused,
            start_delay_ms: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoRule {
    pub name: String,
    pub window_class: Option<String>,
    pub window_title: Option<String>,
    pub process: Option<String>,
    pub profile: Option<String>,
    pub preset: Option<String>,
    pub delay_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoConfig {
    pub enabled: bool,
    pub poll_interval_ms: u64,
    pub rules: Vec<AutoRule>,
}

impl Default for AutoConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            poll_interval_ms: 1000,
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Profile {
    pub primary_enabled: Option<bool>,
    pub primary_color: Option<Color>,
    pub primary_width_percent: Option<f32>,
    pub outer_enabled: Option<bool>,
    pub outer_color: Option<Color>,
    pub outer_width_percent: Option<f32>,
    pub aspect: Option<AspectMode>,
    pub sidebar_color: Option<Color>,
    pub image_path: Option<PathBuf>,
    pub clear_image: bool,
    pub monitor: Option<MonitorTarget>,
    pub start_delay_ms: Option<u64>,
}

/// Folder of a lightgun driver, and whether auto-show may start it.
///
/// `path` is the directory that contains `LightgunMono.exe`. The interpreter
/// and the program name are fixed. `None` means search under `~/Games`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DriverSettings {
    pub path: Option<String>,
    pub autostart: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    pub settings: Settings,
    pub auto: AutoConfig,
    pub profiles: BTreeMap<String, Profile>,
    pub driver: DriverSettings,
}

pub const DEFAULT_TEMPLATE: &str = r##"# AimBorder configuration
# Screen border overlay for Sinden lightguns on Linux.
# AimBorder is not affiliated with, endorsed by, or sponsored by Sinden Technology.

# "focused", "all", or an output name such as "DP-1" or "eDP-1".
monitor = "focused"

# Milliseconds to wait before the border is mapped.
start_delay_ms = 0

# Optional PNG used instead of the generated border. Keep the center transparent.
# image_path = "/path/to/border.png"

[primary]
enabled = true
color = "#FFFFFF"
width_percent = 2.0

[outer]
enabled = true
color = "#000000"
width_percent = 3.0

[aspect]
# "16:9" uses the full output. "4:3" borders a centered 4:3 rectangle.
mode = "16:9"
# #RRGGBB or #RRGGBBAA. #00000000 leaves the side bars transparent.
sidebar_color = "#000000"

[auto]
enabled = false
poll_interval_ms = 1000

# [[auto.rules]]
# name = "RetroArch"
# window_class = "retroarch"
# window_title = "RetroArch"
# process = "retroarch"
# preset = "default"
# profile = "evening"
# delay_ms = 500

# [profiles.evening]
# start_delay_ms = 0
#
# [profiles.evening.primary]
# color = "#B0B0B0"
# width_percent = 1.2
#
# [profiles.evening.outer]
# enabled = true
# color = "#000000"
# width_percent = 2.0

[driver]
# Folder that contains LightgunMono.exe. Leave unset to search ~/Games.
# The interpreter and the program name stay fixed. A leading ~/ is expanded.
# path = "~/Games/SindenLightgun/Lightgun"
# Start the driver once when per-game auto-show turns the border on.
# The driver is not stopped when the game closes or the border hides.
autostart = false
"##;

impl Config {
    pub fn from_toml_str(text: &str) -> Result<Self> {
        if text.len() as u64 > MAX_CONFIG_BYTES {
            return Err(Error::new(format!(
                "config exceeds the {MAX_CONFIG_BYTES} byte limit"
            )));
        }
        let file: FileConfig = toml::from_str(text)?;
        file.into_config()
    }

    pub fn to_toml_string(&self) -> Result<String> {
        Ok(toml::to_string_pretty(&FileConfig::from_config(self))?)
    }

    pub fn profile_names(&self) -> Vec<String> {
        self.profiles.keys().cloned().collect()
    }

    pub fn resolve_profile(&self, name: &str) -> Result<Settings> {
        if name.eq_ignore_ascii_case("default") {
            return Ok(self.settings.clone());
        }
        let profile = self.profiles.get(name).ok_or_else(|| {
            let known = self.profile_names().join(", ");
            Error::new(format!(
                "unknown profile {name:?}; available profiles: {known}"
            ))
        })?;
        Ok(apply_profile(&self.settings, profile))
    }
}

pub fn apply_profile(base: &Settings, profile: &Profile) -> Settings {
    let mut settings = base.clone();
    if let Some(value) = profile.primary_enabled {
        settings.primary_enabled = value;
    }
    if let Some(value) = profile.primary_color {
        settings.primary_color = value;
    }
    if let Some(value) = profile.primary_width_percent {
        settings.primary_width_percent = value;
    }
    if let Some(value) = profile.outer_enabled {
        settings.outer_enabled = value;
    }
    if let Some(value) = profile.outer_color {
        settings.outer_color = value;
    }
    if let Some(value) = profile.outer_width_percent {
        settings.outer_width_percent = value;
    }
    if let Some(value) = profile.aspect {
        settings.aspect = value;
    }
    if let Some(value) = profile.sidebar_color {
        settings.sidebar_color = value;
    }
    if let Some(path) = &profile.image_path {
        settings.image_path = Some(path.clone());
    } else if profile.clear_image {
        settings.image_path = None;
    }
    if let Some(monitor) = &profile.monitor {
        settings.monitor = monitor.clone();
    }
    if let Some(delay) = profile.start_delay_ms {
        settings.start_delay_ms = delay;
    }
    settings
}

/// Load `path`. A missing file is the built-in default, not an error.
pub fn load_config(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let bytes = fsutil::read_limited(path, MAX_CONFIG_BYTES)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::new(format!("{} is not valid UTF-8", path.display())))?;
    Config::from_toml_str(text)
}

pub fn save_config(path: &Path, config: &Config) -> Result<()> {
    let text = config.to_toml_string()?;
    fsutil::write_private_file(path, text.as_bytes())
}

pub fn init_config(path: &Path, force: bool) -> Result<()> {
    if path.exists() && !force {
        return Err(Error::new(format!(
            "{} already exists; pass --force to replace it",
            path.display()
        )));
    }
    if path.exists() && fsutil::path_is_symlink(path) {
        return Err(Error::new(format!(
            "{} is a symlink; refusing to replace it",
            path.display()
        )));
    }
    // Validate the template itself before publishing it.
    let _ = Config::from_toml_str(DEFAULT_TEMPLATE)?;
    fsutil::write_private_file(path, DEFAULT_TEMPLATE.as_bytes())
}

pub fn parse_aspect(value: &str) -> Result<AspectMode> {
    match value.trim() {
        "16:9" => Ok(AspectMode::SixteenNine),
        "4:3" => Ok(AspectMode::FourThree),
        other => Err(Error::new(format!(
            "aspect {other:?} must be \"16:9\" or \"4:3\""
        ))),
    }
}

pub fn parse_monitor(value: &str) -> Result<MonitorTarget> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NAME_LEN {
        return Err(Error::new(format!("monitor name {value:?} is invalid")));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch == '/' || ch == '\\')
    {
        return Err(Error::new(format!(
            "monitor name {value:?} contains a forbidden character"
        )));
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "focused" => Ok(MonitorTarget::Focused),
        "all" => Ok(MonitorTarget::All),
        _ => Ok(MonitorTarget::Name(trimmed.to_string())),
    }
}

pub fn clamp_primary_width(value: f32) -> Result<f32> {
    quantize_width(
        "primary width_percent",
        value,
        PRIMARY_WIDTH_MIN,
        PRIMARY_WIDTH_MAX,
    )
}

pub fn clamp_outer_width(value: f32) -> Result<f32> {
    quantize_width(
        "outer width_percent",
        value,
        OUTER_WIDTH_MIN,
        OUTER_WIDTH_MAX,
    )
}

fn quantize_width(name: &str, value: f32, min: f32, max: f32) -> Result<f32> {
    if !value.is_finite() {
        return Err(Error::new(format!("{name} must be a finite number")));
    }
    let clamped = value.clamp(min, max);
    let rounded = (f64::from(clamped) * 10_000.0).round() / 10_000.0;
    Ok(rounded as f32)
}

pub fn check_delay(value: u64) -> Result<u64> {
    if value > MAX_DELAY_MS {
        return Err(Error::new(format!(
            "delay {value} ms exceeds the {MAX_DELAY_MS} ms limit"
        )));
    }
    Ok(value)
}

fn clamp_poll(value: u64) -> u64 {
    value.clamp(MIN_POLL_MS, MAX_POLL_MS)
}

fn optional_text(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn check_label(kind: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_NAME_LEN {
        return Err(Error::new(format!("{kind} name {value:?} is invalid")));
    }
    if value.chars().any(|ch| ch.is_control()) {
        return Err(Error::new(format!(
            "{kind} name {value:?} contains a control character"
        )));
    }
    Ok(())
}

fn parse_image_opt(value: Option<String>) -> Result<Option<PathBuf>> {
    let Some(value) = optional_text(value) else {
        return Ok(None);
    };
    if value.len() > 4096 || value.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(Error::new("image_path contains a forbidden character"));
    }
    Ok(Some(PathBuf::from(value)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileConfig {
    monitor: String,
    start_delay_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_path: Option<String>,
    primary: PrimaryFile,
    outer: OuterFile,
    aspect: AspectFile,
    auto: AutoFile,
    #[serde(default)]
    driver: DriverFile,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    profiles: BTreeMap<String, ProfileFile>,
}

impl Default for FileConfig {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct PrimaryFile {
    enabled: bool,
    color: String,
    width_percent: f32,
}

impl Default for PrimaryFile {
    fn default() -> Self {
        Self {
            enabled: true,
            color: "#FFFFFF".to_string(),
            width_percent: 2.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct OuterFile {
    enabled: bool,
    color: String,
    width_percent: f32,
}

impl Default for OuterFile {
    fn default() -> Self {
        Self {
            enabled: true,
            color: "#000000".to_string(),
            width_percent: 3.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct AspectFile {
    mode: String,
    sidebar_color: String,
}

impl Default for AspectFile {
    fn default() -> Self {
        Self {
            mode: "16:9".to_string(),
            sidebar_color: "#000000".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct AutoFile {
    enabled: bool,
    poll_interval_ms: u64,
    rules: Vec<RuleFile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct DriverFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    autostart: bool,
}

impl Default for AutoFile {
    fn default() -> Self {
        Self {
            enabled: false,
            poll_interval_ms: 1000,
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct RuleFile {
    name: String,
    window_class: Option<String>,
    window_title: Option<String>,
    process: Option<String>,
    profile: Option<String>,
    preset: Option<String>,
    delay_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct ProfileFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    monitor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_delay_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_path: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    clear_image: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary: Option<PrimaryOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outer: Option<OuterOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aspect: Option<AspectOverride>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct PrimaryOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width_percent: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct OuterOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width_percent: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct AspectOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sidebar_color: Option<String>,
}

impl FileConfig {
    fn from_config(config: &Config) -> Self {
        Self {
            monitor: config.settings.monitor.as_config_string(),
            start_delay_ms: config.settings.start_delay_ms,
            image_path: config
                .settings
                .image_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            primary: PrimaryFile {
                enabled: config.settings.primary_enabled,
                color: config.settings.primary_color.to_hex(),
                width_percent: config.settings.primary_width_percent,
            },
            outer: OuterFile {
                enabled: config.settings.outer_enabled,
                color: config.settings.outer_color.to_hex(),
                width_percent: config.settings.outer_width_percent,
            },
            aspect: AspectFile {
                mode: config.settings.aspect.as_str().to_string(),
                sidebar_color: config.settings.sidebar_color.to_hex(),
            },
            auto: AutoFile {
                enabled: config.auto.enabled,
                poll_interval_ms: config.auto.poll_interval_ms,
                rules: config
                    .auto
                    .rules
                    .iter()
                    .map(|rule| RuleFile {
                        name: rule.name.clone(),
                        window_class: rule.window_class.clone(),
                        window_title: rule.window_title.clone(),
                        process: rule.process.clone(),
                        profile: rule.profile.clone(),
                        preset: rule.preset.clone(),
                        delay_ms: rule.delay_ms,
                    })
                    .collect(),
            },
            driver: DriverFile {
                path: config.driver.path.clone(),
                autostart: config.driver.autostart,
            },
            profiles: config
                .profiles
                .iter()
                .map(|(name, profile)| (name.clone(), ProfileFile::from_profile(profile)))
                .collect(),
        }
    }

    fn into_config(self) -> Result<Config> {
        if self.profiles.len() > MAX_PROFILES {
            return Err(Error::new(format!(
                "config has {} profiles; the limit is {MAX_PROFILES}",
                self.profiles.len()
            )));
        }
        if self.auto.rules.len() > MAX_RULES {
            return Err(Error::new(format!(
                "config has {} auto rules; the limit is {MAX_RULES}",
                self.auto.rules.len()
            )));
        }
        let settings = Settings {
            primary_enabled: self.primary.enabled,
            primary_color: Color::parse(&self.primary.color)?,
            primary_width_percent: clamp_primary_width(self.primary.width_percent)?,
            outer_enabled: self.outer.enabled,
            outer_color: Color::parse(&self.outer.color)?,
            outer_width_percent: clamp_outer_width(self.outer.width_percent)?,
            aspect: parse_aspect(&self.aspect.mode)?,
            sidebar_color: Color::parse(&self.aspect.sidebar_color)?,
            image_path: parse_image_opt(self.image_path)?,
            monitor: parse_monitor(&self.monitor)?,
            start_delay_ms: check_delay(self.start_delay_ms)?,
        };
        let mut rules = Vec::with_capacity(self.auto.rules.len());
        for rule in self.auto.rules {
            check_label("rule", &rule.name)?;
            let window_class = optional_text(rule.window_class);
            let window_title = optional_text(rule.window_title);
            let process = optional_text(rule.process);
            if window_class.is_none() && window_title.is_none() && process.is_none() {
                return Err(Error::new(format!(
                    "auto rule {:?} needs a window_class, window_title, or process",
                    rule.name
                )));
            }
            let delay_ms = match rule.delay_ms {
                Some(delay) => Some(check_delay(delay)?),
                None => None,
            };
            if let Some(profile) = rule.profile.as_deref() {
                check_label("profile", profile)?;
            }
            if let Some(preset) = rule.preset.as_deref() {
                check_label("preset", preset)?;
            }
            rules.push(AutoRule {
                name: rule.name.trim().to_string(),
                window_class,
                window_title,
                process,
                profile: optional_text(rule.profile),
                preset: optional_text(rule.preset),
                delay_ms,
            });
        }
        let mut profiles = BTreeMap::new();
        for (name, profile) in self.profiles {
            check_label("profile", &name)?;
            if name.eq_ignore_ascii_case("default") {
                return Err(Error::new(
                    "profile name \"default\" is reserved for the base config",
                ));
            }
            profiles.insert(name, profile.into_profile()?);
        }
        Ok(Config {
            settings,
            auto: AutoConfig {
                enabled: self.auto.enabled,
                poll_interval_ms: clamp_poll(self.auto.poll_interval_ms),
                rules,
            },
            profiles,
            driver: normalize_driver(self.driver)?,
        })
    }
}

fn normalize_driver(file: DriverFile) -> Result<DriverSettings> {
    let path = match file.path {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.len() > 4096
                || trimmed.chars().any(|ch| ch == '\0' || ch.is_control())
            {
                Err(Error::new(
                    "driver path contains a forbidden character or is too long",
                ))?
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    };
    Ok(DriverSettings {
        path,
        autostart: file.autostart,
    })
}

/// Change `autostart` in `[driver]` and leave every other line alone.
pub fn set_autostart_text(text: &str, enabled: bool) -> Result<String> {
    let value = if enabled { "true" } else { "false" };
    let ends_with_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if ends_with_newline && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let header = lines
        .iter()
        .position(|line| section_name(line) == Some("driver"));
    let Some(header) = header else {
        if lines.iter().any(|line| !line.is_empty()) {
            lines.push(String::new());
        }
        lines.push("[driver]".to_string());
        lines.push(format!("autostart = {value}"));
        return finish_autostart(lines);
    };
    let section_end = lines
        .iter()
        .enumerate()
        .skip(header + 1)
        .find_map(|(index, line)| section_name(line).map(|_| index))
        .unwrap_or(lines.len());
    if let Some(index) = lines[header + 1..section_end]
        .iter()
        .position(|line| is_autostart_assignment(line))
    {
        let index = header + 1 + index;
        let comment = split_toml_comment(&lines[index]).1;
        let mut updated = format!("autostart = {value}");
        if let Some(comment) = comment {
            if !comment.starts_with(' ') {
                updated.push(' ');
            }
            updated.push_str(comment);
        }
        lines[index] = updated;
    } else {
        lines.insert(header + 1, format!("autostart = {value}"));
    }
    finish_autostart(lines)
}

fn finish_autostart(lines: Vec<String>) -> Result<String> {
    let mut text = lines.join("\n");
    text.push('\n');
    Config::from_toml_str(&text)?;
    Ok(text)
}

fn section_name(line: &str) -> Option<&str> {
    let (code, _) = split_toml_comment(line);
    let trimmed = code.trim();
    let name = trimmed.strip_prefix('[')?.strip_suffix(']')?.trim();
    if name.is_empty() || name.contains('[') || name.contains(']') {
        None
    } else {
        Some(name)
    }
}

fn is_autostart_assignment(line: &str) -> bool {
    let (code, _) = split_toml_comment(line);
    let code = code.trim();
    let Some(rest) = code.strip_prefix("autostart") else {
        return false;
    };
    rest.trim_start().starts_with('=')
}

fn split_toml_comment(line: &str) -> (&str, Option<&str>) {
    let mut in_single = false;
    let mut in_double = false;
    for (index, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return (&line[..index], Some(&line[index..])),
            _ => {}
        }
    }
    (line, None)
}

/// Publish `autostart` without rewriting the rest of an existing config.
///
/// The caller holds the driver lock. A missing file becomes the commented
/// default config with the requested value. A symlink is left untouched.
pub fn write_driver_autostart(path: &Path, enabled: bool) -> Result<()> {
    let existing = match fsutil::read_limited(path, MAX_CONFIG_BYTES) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.to_string().contains("No such file") || !path.exists() => None,
        Err(err) => return Err(err),
    };
    let current = match &existing {
        Some(bytes) => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| Error::new(format!("{} is not valid UTF-8", path.display())))?;
            Config::from_toml_str(text)?;
            text.to_string()
        }
        None => DEFAULT_TEMPLATE.to_string(),
    };
    let updated = set_autostart_text(&current, enabled)?;
    if let Some(previous) = &existing {
        let again = fsutil::read_limited(path, MAX_CONFIG_BYTES)?;
        if again.as_slice() != previous.as_slice() {
            return Err(Error::new(
                "config changed while updating driver auto-start; left it unchanged",
            ));
        }
    }
    fsutil::write_private_file(path, updated.as_bytes())
}

impl ProfileFile {
    fn from_profile(profile: &Profile) -> Self {
        let primary = PrimaryOverride {
            enabled: profile.primary_enabled,
            color: profile.primary_color.map(Color::to_hex),
            width_percent: profile.primary_width_percent,
        };
        let outer = OuterOverride {
            enabled: profile.outer_enabled,
            color: profile.outer_color.map(Color::to_hex),
            width_percent: profile.outer_width_percent,
        };
        let aspect = AspectOverride {
            mode: profile.aspect.map(|mode| mode.as_str().to_string()),
            sidebar_color: profile.sidebar_color.map(Color::to_hex),
        };
        Self {
            monitor: profile
                .monitor
                .as_ref()
                .map(MonitorTarget::as_config_string),
            start_delay_ms: profile.start_delay_ms,
            image_path: profile
                .image_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            clear_image: profile.clear_image,
            primary: if primary.is_empty() {
                None
            } else {
                Some(primary)
            },
            outer: if outer.is_empty() { None } else { Some(outer) },
            aspect: if aspect.is_empty() {
                None
            } else {
                Some(aspect)
            },
        }
    }

    fn into_profile(self) -> Result<Profile> {
        let primary = self.primary.unwrap_or_default();
        let outer = self.outer.unwrap_or_default();
        let aspect = self.aspect.unwrap_or_default();
        Ok(Profile {
            primary_enabled: primary.enabled,
            primary_color: primary.color.as_deref().map(Color::parse).transpose()?,
            primary_width_percent: primary.width_percent.map(clamp_primary_width).transpose()?,
            outer_enabled: outer.enabled,
            outer_color: outer.color.as_deref().map(Color::parse).transpose()?,
            outer_width_percent: outer.width_percent.map(clamp_outer_width).transpose()?,
            aspect: aspect.mode.as_deref().map(parse_aspect).transpose()?,
            sidebar_color: aspect
                .sidebar_color
                .as_deref()
                .map(Color::parse)
                .transpose()?,
            image_path: parse_image_opt(self.image_path)?,
            clear_image: self.clear_image,
            monitor: self.monitor.as_deref().map(parse_monitor).transpose()?,
            start_delay_ms: self.start_delay_ms.map(check_delay).transpose()?,
        })
    }
}

impl PrimaryOverride {
    fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.color.is_none() && self.width_percent.is_none()
    }
}

impl OuterOverride {
    fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.color.is_none() && self.width_percent.is_none()
    }
}

impl AspectOverride {
    fn is_empty(&self) -> bool {
        self.mode.is_none() && self.sidebar_color.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn defaults_and_template_match() {
        let parsed = Config::from_toml_str(DEFAULT_TEMPLATE).unwrap();
        assert_eq!(parsed, Config::default());
        assert!(parsed.settings.primary_enabled);
        assert_eq!(parsed.settings.primary_color.to_hex(), "#FFFFFF");
        assert_eq!(parsed.settings.primary_width_percent, 2.0);
        assert!(parsed.settings.outer_enabled);
        assert_eq!(parsed.settings.outer_width_percent, 3.0);
        assert_eq!(parsed.settings.aspect, AspectMode::SixteenNine);
        assert_eq!(parsed.settings.monitor, MonitorTarget::Focused);
        assert!(!parsed.auto.enabled);
        assert!(parsed.auto.rules.is_empty());
    }

    #[test]
    fn clamps_widths_and_poll_and_rejects_bad_color() {
        let text = r##"
            monitor = "DP-1"
            [primary]
            color = "#FFFFFF"
            width_percent = 100
            [outer]
            color = "#000000"
            width_percent = -4
            [aspect]
            mode = "4:3"
            sidebar_color = "#00000080"
            [auto]
            poll_interval_ms = 1
        "##;
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.settings.primary_width_percent, 25.0);
        assert_eq!(config.settings.outer_width_percent, 0.0);
        assert_eq!(config.settings.aspect, AspectMode::FourThree);
        assert_eq!(config.settings.sidebar_color.to_hex(), "#00000080");
        assert_eq!(config.settings.monitor, MonitorTarget::Name("DP-1".into()));
        assert_eq!(config.auto.poll_interval_ms, MIN_POLL_MS);
        assert!(
            Config::from_toml_str("[primary]\ncolor = \"nope\"\n[outer]\ncolor = \"#000\"\n")
                .is_err()
        );
        let tiny = r#"
            [primary]
            width_percent = 0.01
            [outer]
            width_percent = 0
        "#;
        let config = Config::from_toml_str(tiny).unwrap();
        assert_eq!(config.settings.primary_width_percent, 0.1);
        assert_eq!(config.settings.outer_width_percent, 0.0);
    }

    #[test]
    fn round_trip_and_profile_resolution() {
        let text = r##"
            monitor = "focused"
            start_delay_ms = 15
            image_path = "/tmp/border.png"
            [primary]
            enabled = true
            color = "#FFFFFF"
            width_percent = 2.5
            [outer]
            enabled = false
            color = "#010101"
            width_percent = 1.5
            [aspect]
            mode = "16:9"
            sidebar_color = "#000000"
            [auto]
            enabled = true
            poll_interval_ms = 1500
            [[auto.rules]]
            name = "RetroArch"
            window_class = "retroarch"
            process = "retroarch"
            preset = "blue"
            delay_ms = 400
            [profiles.night]
            monitor = "HDMI-A-1"
            start_delay_ms = 20
            clear_image = true
            [profiles.night.primary]
            color = "#B0B0B0"
            width_percent = 1.25
            [profiles.night.aspect]
            mode = "4:3"
            sidebar_color = "#00000000"
        "##;
        let config = Config::from_toml_str(text).unwrap();
        let again = Config::from_toml_str(&config.to_toml_string().unwrap()).unwrap();
        assert_eq!(config, again);
        let night = config.resolve_profile("night").unwrap();
        assert_eq!(night.primary_color.to_hex(), "#B0B0B0");
        assert_eq!(night.primary_width_percent, 1.25);
        assert!(!night.outer_enabled);
        assert_eq!(night.aspect, AspectMode::FourThree);
        assert_eq!(night.sidebar_color.to_hex(), "#00000000");
        assert_eq!(night.monitor, MonitorTarget::Name("HDMI-A-1".into()));
        assert_eq!(night.start_delay_ms, 20);
        assert!(night.image_path.is_none());
        let base = config.resolve_profile("default").unwrap();
        assert_eq!(base.image_path.unwrap(), PathBuf::from("/tmp/border.png"));
        assert_eq!(base.primary_width_percent, 2.5);
        assert!(config.resolve_profile("missing").is_err());
    }

    #[test]
    fn missing_file_is_default_and_init_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aimborder").join("config.toml");
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded, Config::default());
        init_config(&path, false).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert!(init_config(&path, false).is_err());
        init_config(&path, true).unwrap();
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(load_config(&link).is_err());
    }

    #[test]
    fn oversized_config_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_CONFIG_BYTES + 1).unwrap();
        assert!(load_config(&path).is_err());
    }

    #[test]
    fn missing_driver_section_keeps_the_old_config() {
        let text = "monitor = \"focused\"\nstart_delay_ms = 0\n";
        let config = Config::from_toml_str(text).unwrap();
        assert!(config.driver.path.is_none());
        assert!(!config.driver.autostart);
        assert_eq!(config.settings.monitor, MonitorTarget::Focused);
    }

    #[test]
    fn autostart_edit_preserves_comments_and_other_keys() {
        let text = "# note\nmonitor = \"DP-1\"\n\n[driver]\n# keep this\nautostart = false # inline\npath = \"/tmp/Lightgun\"\n";
        let updated = set_autostart_text(text, true).unwrap();
        assert!(updated.contains("# note"), "{updated}");
        assert!(updated.contains("monitor = \"DP-1\""), "{updated}");
        assert!(updated.contains("# keep this"), "{updated}");
        assert!(updated.contains("autostart = true # inline"), "{updated}");
        assert!(updated.contains("path = \"/tmp/Lightgun\""), "{updated}");
        let parsed = Config::from_toml_str(&updated).unwrap();
        assert!(parsed.driver.autostart);
        assert_eq!(parsed.driver.path.as_deref(), Some("/tmp/Lightgun"));
    }

    #[test]
    fn autostart_write_creates_a_missing_file_and_updates_an_existing_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aimborder").join("config.toml");
        write_driver_autostart(&path, true).unwrap();
        let created = std::fs::read_to_string(&path).unwrap();
        assert!(created.contains("autostart = true"), "{created}");
        assert!(created.contains("# AimBorder configuration"), "{created}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        write_driver_autostart(&path, false).unwrap();
        let updated = std::fs::read_to_string(&path).unwrap();
        assert!(updated.contains("autostart = false"), "{updated}");
        assert!(updated.contains("# AimBorder configuration"), "{updated}");
        assert!(!load_config(&path).unwrap().driver.autostart);
    }
}
