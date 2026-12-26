//! Software border renderer for Wayland `ARGB8888` (premultiplied, little-endian).

use crate::color::Color;
use crate::config::{AspectMode, Settings};
use crate::image::{scale_rgba, RgbaImage, ScaleMode};

/// Centered 4:3 rectangle. `rect_w = min(width, round(height * 4 / 3))`.
pub fn four_three_rect(width: u32, height: u32) -> (u32, u32, u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0, width, height);
    }
    let ideal = ((f64::from(height) * 4.0) / 3.0).round();
    let ideal = if ideal.is_finite() && ideal > 0.0 {
        ideal.min(f64::from(u32::MAX)) as u32
    } else {
        width
    };
    let rect_w = ideal.min(width);
    let rect_x = width.saturating_sub(rect_w) / 2;
    (rect_x, 0, rect_w, height)
}

pub fn percent_to_px(height: u32, percent: f32) -> u32 {
    if height == 0 || percent.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return 0;
    }
    let value = f64::from(height) * f64::from(percent) / 100.0;
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let rounded = value.round();
    if rounded >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        rounded as u32
    }
}

fn edge_distance(x: u32, y: u32, width: u32, height: u32) -> u32 {
    let right = width.saturating_sub(1).saturating_sub(x);
    let bottom = height.saturating_sub(1).saturating_sub(y);
    x.min(y).min(right).min(bottom)
}

fn put_pixel(buf: &mut [u8], index: usize, pixel: [u8; 4]) {
    buf[index..index + 4].copy_from_slice(&pixel);
}

/// Fill `buf` (`width * height * 4` bytes) with a premultiplied ARGB8888 frame.
pub fn render_argb8888(
    settings: &Settings,
    image: Option<&RgbaImage>,
    width: u32,
    height: u32,
    buf: &mut [u8],
    scale: ScaleMode,
) {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || buf.len() < expected {
        return;
    }
    if let Some(image) = image {
        render_image(image, width, height, buf, scale);
        return;
    }
    render_border(settings, width, height, buf);
}

fn render_image(image: &RgbaImage, width: u32, height: u32, buf: &mut [u8], scale: ScaleMode) {
    let scaled = if image.width == width && image.height == height {
        None
    } else {
        Some(scale_rgba(image, width, height, scale))
    };
    let source = scaled.as_ref().unwrap_or(image);
    for y in 0..height {
        for x in 0..width {
            let src = ((y as usize) * (source.width as usize) + (x as usize)) * 4;
            let pixel = if src + 3 < source.pixels.len() {
                crate::color::premultiply(
                    source.pixels[src],
                    source.pixels[src + 1],
                    source.pixels[src + 2],
                    source.pixels[src + 3],
                )
            } else {
                [0, 0, 0, 0]
            };
            let dst = ((y as usize) * (width as usize) + (x as usize)) * 4;
            put_pixel(buf, dst, pixel);
        }
    }
}

fn render_border(settings: &Settings, width: u32, height: u32, buf: &mut [u8]) {
    let (origin_x, origin_y, rect_w, rect_h, sidebar) = match settings.aspect {
        AspectMode::SixteenNine => (0, 0, width, height, None),
        AspectMode::FourThree => {
            let (x, y, w, h) = four_three_rect(width, height);
            (x, y, w, h, Some(settings.sidebar_color))
        }
    };
    let outer_px = if settings.outer_enabled {
        percent_to_px(height, settings.outer_width_percent)
    } else {
        0
    };
    let primary_px = if settings.primary_enabled {
        percent_to_px(height, settings.primary_width_percent)
    } else {
        0
    };
    let outer = settings.outer_color.to_argb8888_premultiplied();
    let primary = settings.primary_color.to_argb8888_premultiplied();
    let side = sidebar.map(Color::to_argb8888_premultiplied);
    let clear = [0, 0, 0, 0];
    for y in 0..height {
        for x in 0..width {
            let pixel =
                if x < origin_x || y < origin_y || x >= origin_x + rect_w || y >= origin_y + rect_h
                {
                    side.unwrap_or(clear)
                } else {
                    let dist = edge_distance(x - origin_x, y - origin_y, rect_w, rect_h);
                    if outer_px > 0 && dist < outer_px {
                        outer
                    } else if primary_px > 0 && dist < outer_px.saturating_add(primary_px) {
                        primary
                    } else {
                        clear
                    }
                };
            let index = ((y as usize) * (width as usize) + (x as usize)) * 4;
            put_pixel(buf, index, pixel);
        }
    }
}

pub fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let index = ((y as usize) * (width as usize) + (x as usize)) * 4;
    [buf[index], buf[index + 1], buf[index + 2], buf[index + 3]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{decode_png_bytes, encode_rgba_png};

    fn settings_border(outer_pct: f32, primary_pct: f32, outer_on: bool) -> Settings {
        Settings {
            outer_enabled: outer_on,
            outer_width_percent: outer_pct,
            primary_width_percent: primary_pct,
            outer_color: Color::rgb(0, 0, 0),
            primary_color: Color::rgb(255, 255, 255),
            aspect: AspectMode::SixteenNine,
            ..Settings::default()
        }
    }

    #[test]
    fn sixteen_nine_outer_then_primary_then_clear() {
        let settings = settings_border(10.0, 5.0, true);
        let (w, h) = (80, 40);
        // 10% of 40 = 4px outer, 5% of 40 = 2px primary.
        assert_eq!(percent_to_px(h, 10.0), 4);
        assert_eq!(percent_to_px(h, 5.0), 2);
        let mut buf = vec![0_u8; (w * h * 4) as usize];
        render_argb8888(&settings, None, w, h, &mut buf, ScaleMode::Nearest);
        let black = [0, 0, 0, 255];
        let white = [255, 255, 255, 255];
        let clear = [0, 0, 0, 0];
        assert_eq!(pixel_at(&buf, w, 0, 20), black);
        assert_eq!(pixel_at(&buf, w, 3, 20), black);
        assert_eq!(pixel_at(&buf, w, 4, 20), white);
        assert_eq!(pixel_at(&buf, w, 5, 20), white);
        assert_eq!(pixel_at(&buf, w, 6, 20), clear);
        assert_eq!(pixel_at(&buf, w, 40, 20), clear);
        // Top edge follows the same thicknesses.
        assert_eq!(pixel_at(&buf, w, 40, 0), black);
        assert_eq!(pixel_at(&buf, w, 40, 4), white);
        assert_eq!(pixel_at(&buf, w, 40, 6), clear);
    }

    #[test]
    fn thin_no_outer_has_no_black_ring() {
        let settings = settings_border(10.0, 5.0, false);
        let (w, h) = (40, 20);
        let mut buf = vec![0_u8; (w * h * 4) as usize];
        render_argb8888(&settings, None, w, h, &mut buf, ScaleMode::Nearest);
        let white = [255, 255, 255, 255];
        let clear = [0, 0, 0, 0];
        assert_eq!(percent_to_px(h, 5.0), 1);
        assert_eq!(pixel_at(&buf, w, 0, 10), white);
        assert_eq!(pixel_at(&buf, w, 1, 10), clear);
        assert_eq!(pixel_at(&buf, w, 20, 10), clear);
    }

    #[test]
    fn four_three_sidebar_and_inset_border() {
        let mut settings = settings_border(10.0, 10.0, true);
        settings.aspect = AspectMode::FourThree;
        settings.sidebar_color = Color::rgb(0, 0, 255);
        let (w, h) = (100, 30);
        // round(30 * 4 / 3) = round(40) = 40. rect_x = (100 - 40) / 2 = 30.
        let (x, y, rw, rh) = four_three_rect(w, h);
        assert_eq!((x, y, rw, rh), (30, 0, 40, 30));
        let mut buf = vec![0_u8; (w * h * 4) as usize];
        render_argb8888(&settings, None, w, h, &mut buf, ScaleMode::Nearest);
        let blue = [255, 0, 0, 255];
        let black = [0, 0, 0, 255];
        let white = [255, 255, 255, 255];
        let clear = [0, 0, 0, 0];
        assert_eq!(pixel_at(&buf, w, 0, 15), blue);
        assert_eq!(pixel_at(&buf, w, 29, 15), blue);
        // 10% of height 30 = 3px outer, then 3px primary inside the 4:3 rect.
        assert_eq!(pixel_at(&buf, w, 30, 15), black);
        assert_eq!(pixel_at(&buf, w, 32, 15), black);
        assert_eq!(pixel_at(&buf, w, 33, 15), white);
        assert_eq!(pixel_at(&buf, w, 35, 15), white);
        assert_eq!(pixel_at(&buf, w, 36, 15), clear);
        assert_eq!(pixel_at(&buf, w, 70, 15), blue);
    }

    #[test]
    fn transparent_sidebar_stays_clear() {
        let settings = Settings {
            aspect: AspectMode::FourThree,
            sidebar_color: Color::parse("#00000000").unwrap(),
            outer_enabled: false,
            primary_enabled: false,
            ..Settings::default()
        };
        let (w, h) = (90, 30);
        let mut buf = vec![1_u8; (w * h * 4) as usize];
        render_argb8888(&settings, None, w, h, &mut buf, ScaleMode::Nearest);
        assert_eq!(pixel_at(&buf, w, 0, 10), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&buf, w, 45, 15), [0, 0, 0, 0]);
    }

    #[test]
    fn png_image_keeps_transparent_center() {
        let mut pixels = vec![0_u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let i = (y * 4 + x) * 4;
                let border = x == 0 || y == 0 || x == 3 || y == 3;
                if border {
                    pixels[i] = 255;
                    pixels[i + 3] = 255;
                }
            }
        }
        let encoded = encode_rgba_png(4, 4, &pixels).unwrap();
        let image = decode_png_bytes(&encoded).unwrap();
        let mut buf = vec![7_u8; 4 * 4 * 4];
        render_argb8888(
            &Settings::default(),
            Some(&image),
            4,
            4,
            &mut buf,
            ScaleMode::Nearest,
        );
        let red = [0, 0, 255, 255];
        assert_eq!(pixel_at(&buf, 4, 0, 0), red);
        assert_eq!(pixel_at(&buf, 4, 3, 2), red);
        assert_eq!(pixel_at(&buf, 4, 1, 1), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&buf, 4, 2, 2), [0, 0, 0, 0]);
    }
}
