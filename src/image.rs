//! PNG loading and scaling. Wayland buffers are premultiplied later, at draw time.

use std::io::Read;
use std::path::Path;

use crate::error::{Error, Result};
use crate::fsutil::{self, open_regular_no_follow};
use crate::limits::{MAX_PNG_BYTES, MAX_PNG_DECODED_BYTES, MAX_PNG_DIM};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleMode {
    Nearest,
    Bilinear,
}

pub fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::new("png dimensions must be non-zero"));
    }
    if width > MAX_PNG_DIM || height > MAX_PNG_DIM {
        return Err(Error::new(format!(
            "png is {width}x{height}; the limit is {MAX_PNG_DIM}x{MAX_PNG_DIM}"
        )));
    }
    let bytes = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4);
    if bytes > MAX_PNG_DECODED_BYTES {
        return Err(Error::new(format!(
            "decoded png would be {bytes} bytes; the limit is {MAX_PNG_DECODED_BYTES}"
        )));
    }
    Ok(())
}

pub fn decode_png_bytes(bytes: &[u8]) -> Result<RgbaImage> {
    if bytes.len() as u64 > MAX_PNG_BYTES {
        return Err(Error::new(format!(
            "png is {} bytes; the limit is {MAX_PNG_BYTES}",
            bytes.len()
        )));
    }
    decode_png_reader(std::io::Cursor::new(bytes))
}

pub fn load_png_file(path: &Path) -> Result<RgbaImage> {
    let meta = std::fs::symlink_metadata(path)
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
    let mut file = open_regular_no_follow(path)?;
    let stat = fsutil::fstat_fd(&file)?;
    if stat.st_size < 0 || stat.st_size as u64 > MAX_PNG_BYTES {
        return Err(Error::new(format!(
            "image {} exceeds the {MAX_PNG_BYTES} byte limit",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PNG_BYTES {
        return Err(Error::new(format!(
            "image {} exceeds the {MAX_PNG_BYTES} byte limit",
            path.display()
        )));
    }
    decode_png_bytes(&bytes)
}

fn decode_png_reader(reader: impl Read) -> Result<RgbaImage> {
    let mut decoder = png::Decoder::new(reader);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    check_dimensions(width, height)?;
    let buffer_size = reader.output_buffer_size();
    if buffer_size as u64 > MAX_PNG_DECODED_BYTES {
        return Err(Error::new(
            "decoded png exceeds the memory limit before it can be expanded",
        ));
    }
    let mut raw = vec![0_u8; buffer_size];
    let info = reader.next_frame(&mut raw)?;
    let pixels = to_rgba(info.color_type, &raw, width, height)?;
    Ok(RgbaImage {
        width,
        height,
        pixels,
    })
}

fn to_rgba(color: png::ColorType, raw: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let count = (width as usize).saturating_mul(height as usize);
    match color {
        png::ColorType::Rgba => {
            if raw.len() < count * 4 {
                return Err(Error::new("png rgba buffer is short"));
            }
            Ok(raw[..count * 4].to_vec())
        }
        png::ColorType::Rgb => {
            if raw.len() < count * 3 {
                return Err(Error::new("png rgb buffer is short"));
            }
            let mut out = vec![0_u8; count * 4];
            for i in 0..count {
                out[i * 4] = raw[i * 3];
                out[i * 4 + 1] = raw[i * 3 + 1];
                out[i * 4 + 2] = raw[i * 3 + 2];
                out[i * 4 + 3] = 255;
            }
            Ok(out)
        }
        png::ColorType::Grayscale => {
            if raw.len() < count {
                return Err(Error::new("png grayscale buffer is short"));
            }
            let mut out = vec![0_u8; count * 4];
            for i in 0..count {
                out[i * 4] = raw[i];
                out[i * 4 + 1] = raw[i];
                out[i * 4 + 2] = raw[i];
                out[i * 4 + 3] = 255;
            }
            Ok(out)
        }
        png::ColorType::GrayscaleAlpha => {
            if raw.len() < count * 2 {
                return Err(Error::new("png grayscale-alpha buffer is short"));
            }
            let mut out = vec![0_u8; count * 4];
            for i in 0..count {
                out[i * 4] = raw[i * 2];
                out[i * 4 + 1] = raw[i * 2];
                out[i * 4 + 2] = raw[i * 2];
                out[i * 4 + 3] = raw[i * 2 + 1];
            }
            Ok(out)
        }
        other => Err(Error::new(format!("unsupported png color type {other:?}"))),
    }
}

pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    check_dimensions(width, height)?;
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() < expected {
        return Err(Error::new("png encode buffer is short"));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|err| Error::new(format!("png encode: {err}")))?;
        writer
            .write_image_data(&rgba[..expected])
            .map_err(|err| Error::new(format!("png encode: {err}")))?;
    }
    Ok(out)
}

pub fn scale_rgba(src: &RgbaImage, dst_w: u32, dst_h: u32, mode: ScaleMode) -> RgbaImage {
    if dst_w == 0 || dst_h == 0 || src.width == 0 || src.height == 0 {
        return RgbaImage {
            width: dst_w,
            height: dst_h,
            pixels: vec![
                0;
                (dst_w as usize)
                    .saturating_mul(dst_h as usize)
                    .saturating_mul(4)
            ],
        };
    }
    if src.width == dst_w && src.height == dst_h {
        return src.clone();
    }
    match mode {
        ScaleMode::Nearest => scale_nearest(src, dst_w, dst_h),
        ScaleMode::Bilinear => scale_bilinear(src, dst_w, dst_h),
    }
}

fn sample(src: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let x = x.min(src.width.saturating_sub(1));
    let y = y.min(src.height.saturating_sub(1));
    let i = ((y as usize) * (src.width as usize) + (x as usize)) * 4;
    if i + 3 >= src.pixels.len() {
        return [0, 0, 0, 0];
    }
    [
        src.pixels[i],
        src.pixels[i + 1],
        src.pixels[i + 2],
        src.pixels[i + 3],
    ]
}

fn scale_nearest(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let mut pixels = vec![0_u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h {
        let sy = ((u64::from(y) * u64::from(src.height)) / u64::from(dst_h)) as u32;
        for x in 0..dst_w {
            let sx = ((u64::from(x) * u64::from(src.width)) / u64::from(dst_w)) as u32;
            let pixel = sample(src, sx, sy);
            let i = ((y as usize) * (dst_w as usize) + (x as usize)) * 4;
            pixels[i..i + 4].copy_from_slice(&pixel);
        }
    }
    RgbaImage {
        width: dst_w,
        height: dst_h,
        pixels,
    }
}

fn scale_bilinear(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let mut pixels = vec![0_u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h {
        let fy = (y as f32 + 0.5) * (src.height as f32) / (dst_h as f32) - 0.5;
        let y0 = fy.floor().max(0.0) as u32;
        let y1 = y0.saturating_add(1).min(src.height - 1);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dst_w {
            let fx = (x as f32 + 0.5) * (src.width as f32) / (dst_w as f32) - 0.5;
            let x0 = fx.floor().max(0.0) as u32;
            let x1 = x0.saturating_add(1).min(src.width - 1);
            let tx = (fx - x0 as f32).clamp(0.0, 1.0);
            let p00 = sample(src, x0, y0);
            let p10 = sample(src, x1, y0);
            let p01 = sample(src, x0, y1);
            let p11 = sample(src, x1, y1);
            let mut pixel = [0_u8; 4];
            for c in 0..4 {
                let a = f32::from(p00[c]) * (1.0 - tx) + f32::from(p10[c]) * tx;
                let b = f32::from(p01[c]) * (1.0 - tx) + f32::from(p11[c]) * tx;
                let v = a * (1.0 - ty) + b * ty;
                pixel[c] = v.round().clamp(0.0, 255.0) as u8;
            }
            let i = ((y as usize) * (dst_w as usize) + (x as usize)) * 4;
            pixels[i..i + 4].copy_from_slice(&pixel);
        }
    }
    RgbaImage {
        width: dst_w,
        height: dst_h,
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Command;

    #[test]
    fn dimension_limits() {
        assert!(check_dimensions(1, 1).is_ok());
        assert!(check_dimensions(MAX_PNG_DIM, 1).is_ok());
        assert!(check_dimensions(MAX_PNG_DIM + 1, 1).is_err());
        assert!(check_dimensions(0, 10).is_err());
        assert!(check_dimensions(MAX_PNG_DIM, MAX_PNG_DIM).is_err());
    }

    #[test]
    fn nearest_scale_replicates_blocks() {
        let src = RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 255, 0, 0, 255, 255],
        };
        let dst = scale_rgba(&src, 4, 1, ScaleMode::Nearest);
        assert_eq!(&dst.pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&dst.pixels[4..8], &[255, 0, 0, 255]);
        assert_eq!(&dst.pixels[8..12], &[0, 0, 255, 255]);
        assert_eq!(&dst.pixels[12..16], &[0, 0, 255, 255]);
    }

    #[test]
    fn bilinear_identity_and_average() {
        let src = RgbaImage {
            width: 2,
            height: 2,
            pixels: vec![0, 0, 0, 255, 100, 0, 0, 255, 0, 0, 0, 255, 100, 0, 0, 255],
        };
        let same = scale_rgba(&src, 2, 2, ScaleMode::Bilinear);
        assert_eq!(same.pixels, src.pixels);
        let one = scale_rgba(&src, 1, 1, ScaleMode::Bilinear);
        assert_eq!(one.pixels.len(), 4);
        assert_eq!(one.pixels[3], 255);
    }

    #[test]
    fn file_rejects_oversize_symlink_and_fifo() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.png");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(MAX_PNG_BYTES + 1).unwrap();
        let err = load_png_file(&big).unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");

        let real = dir.path().join("real.png");
        let bytes = encode_rgba_png(1, 1, &[1, 2, 3, 255]).unwrap();
        std::fs::write(&real, &bytes).unwrap();
        let loaded = load_png_file(&real).unwrap();
        assert_eq!(loaded.pixels, vec![1, 2, 3, 255]);

        let link = dir.path().join("link.png");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(load_png_file(&link)
            .unwrap_err()
            .to_string()
            .contains("symlink"));

        let fifo = dir.path().join("fifo.png");
        let status = Command::new("/usr/bin/mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        let err = load_png_file(&fifo).unwrap_err();
        assert!(
            err.to_string().contains("regular")
                || err.to_string().contains("symlink")
                || err.to_string().contains("fifo"),
            "{err}"
        );

        // A non-image regular file is a decode error, not a panic.
        let junk = dir.path().join("junk.png");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).mode(0o600);
        options
            .open(&junk)
            .unwrap()
            .write_all(b"not a png")
            .unwrap();
        assert!(load_png_file(&junk).is_err());
    }
}
