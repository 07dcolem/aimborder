//! `#RRGGBB` and `#RRGGBBAA` colors, plus Wayland premultiplication.

use crate::error::{Error, Result};

/// Straight (non-premultiplied) sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    pub fn parse(input: &str) -> Result<Self> {
        let text = input.trim();
        let hex = text
            .strip_prefix('#')
            .ok_or_else(|| Error::new(format!("color {input:?} must start with '#'")))?;
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::new(format!("color {input:?} is not hexadecimal")));
        }
        let value = u32::from_str_radix(hex, 16)
            .map_err(|_| Error::new(format!("color {input:?} is not hexadecimal")))?;
        match hex.len() {
            6 => Ok(Self::rgb(
                ((value >> 16) & 0xff) as u8,
                ((value >> 8) & 0xff) as u8,
                (value & 0xff) as u8,
            )),
            8 => Ok(Self::rgba(
                ((value >> 24) & 0xff) as u8,
                ((value >> 16) & 0xff) as u8,
                ((value >> 8) & 0xff) as u8,
                (value & 0xff) as u8,
            )),
            _ => Err(Error::new(format!(
                "color {input:?} must be #RRGGBB or #RRGGBBAA"
            ))),
        }
    }

    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }

    /// Little-endian `ARGB8888` bytes: B, G, R, A, with premultiplied color.
    pub fn to_argb8888_premultiplied(self) -> [u8; 4] {
        premultiply(self.r, self.g, self.b, self.a)
    }
}

pub fn premultiply(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    let scale = |channel: u8| -> u8 { ((u16::from(channel) * u16::from(a) + 127) / 255) as u8 };
    [scale(b), scale(g), scale(r), a]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rgb_and_rgba() {
        let white = Color::parse("#ffffff").unwrap();
        assert_eq!(white, Color::rgb(255, 255, 255));
        assert_eq!(white.to_hex(), "#FFFFFF");
        let clear = Color::parse("#00000000").unwrap();
        assert_eq!(clear, Color::rgba(0, 0, 0, 0));
        assert_eq!(clear.to_hex(), "#00000000");
        assert!(Color::parse("FFFFFF").is_err());
        assert!(Color::parse("#GGG").is_err());
        assert!(Color::parse("#12345").is_err());
    }

    #[test]
    fn premultiplies_half_red() {
        // 255 * 128 / 255 rounds to 128 with the +127 bias.
        assert_eq!(premultiply(255, 0, 0, 128), [0, 0, 128, 128]);
        assert_eq!(premultiply(255, 255, 255, 255), [255, 255, 255, 255]);
        assert_eq!(premultiply(10, 20, 30, 0), [0, 0, 0, 0]);
    }
}
