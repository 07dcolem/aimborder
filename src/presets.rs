//! Built-in border presets.

use crate::color::Color;
use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub primary_color: Color,
    pub primary_width: f32,
    pub outer_enabled: bool,
    pub outer_color: Color,
    pub outer_width: f32,
}

const WHITE: Color = Color::rgb(255, 255, 255);
const BLACK: Color = Color::rgb(0, 0, 0);
const CYAN: Color = Color::rgb(0, 255, 255);
const EVENING: Color = Color::rgb(0xB0, 0xB0, 0xB0);

pub static PRESETS: &[Preset] = &[
    Preset {
        name: "default",
        primary_color: WHITE,
        primary_width: 2.0,
        outer_enabled: true,
        outer_color: BLACK,
        outer_width: 3.0,
    },
    Preset {
        name: "blue",
        primary_color: CYAN,
        primary_width: 2.5,
        outer_enabled: true,
        outer_color: BLACK,
        outer_width: 2.5,
    },
    Preset {
        name: "big",
        primary_color: WHITE,
        primary_width: 3.5,
        outer_enabled: true,
        outer_color: BLACK,
        outer_width: 3.5,
    },
    Preset {
        name: "thin-no-outer",
        primary_color: WHITE,
        primary_width: 1.2,
        outer_enabled: false,
        outer_color: BLACK,
        outer_width: 0.0,
    },
    Preset {
        name: "thin-with-outer",
        primary_color: WHITE,
        primary_width: 1.2,
        outer_enabled: true,
        outer_color: BLACK,
        outer_width: 2.0,
    },
    Preset {
        name: "evening",
        primary_color: EVENING,
        primary_width: 1.2,
        outer_enabled: true,
        outer_color: BLACK,
        outer_width: 2.0,
    },
];

pub fn names() -> Vec<String> {
    PRESETS
        .iter()
        .map(|preset| preset.name.to_string())
        .collect()
}

pub fn find(name: &str) -> Result<&'static Preset> {
    PRESETS
        .iter()
        .find(|preset| preset.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            Error::new(format!(
                "unknown preset {name:?}; known presets: {}",
                names().join(", ")
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_values() {
        let default = find("default").unwrap();
        assert_eq!(default.primary_color.to_hex(), "#FFFFFF");
        assert_eq!(default.primary_width, 2.0);
        assert_eq!(default.outer_color.to_hex(), "#000000");
        assert_eq!(default.outer_width, 3.0);
        assert!(default.outer_enabled);

        let blue = find("BLUE").unwrap();
        assert_eq!(blue.primary_color.to_hex(), "#00FFFF");
        assert_eq!(blue.primary_width, 2.5);
        assert_eq!(blue.outer_width, 2.5);

        let big = find("big").unwrap();
        assert_eq!(big.primary_width, 3.5);
        assert_eq!(big.outer_width, 3.5);

        let thin = find("thin-no-outer").unwrap();
        assert!(!thin.outer_enabled);
        assert_eq!(thin.primary_width, 1.2);

        let with = find("thin-with-outer").unwrap();
        assert!(with.outer_enabled);
        assert_eq!(with.outer_width, 2.0);

        let evening = find("evening").unwrap();
        assert_eq!(evening.primary_color.to_hex(), "#B0B0B0");
        assert_eq!(evening.primary_width, 1.2);
        assert_eq!(evening.outer_width, 2.0);

        assert!(find("nope").is_err());
        assert_eq!(names().len(), 6);
    }
}
