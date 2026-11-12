//! JPEG decoding into a framebuffer suitable for `minifb`.
//!
//! OBS Teleport sends already-encoded baseline JPEG frames, so decoding is the
//! only per-frame work the viewer has to do. `jpeg-decoder` is pure Rust and
//! handles YCbCr -> RGB conversion internally.

use std::io::Cursor;

use anyhow::{anyhow, Context, Result};
use jpeg_decoder::{Decoder, PixelFormat};

/// A decoded video frame in `0x00RRGGBB` format (the layout `minifb` expects).
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

/// Decode a JPEG image into a frame.
pub fn decode_jpeg(data: &[u8]) -> Result<Frame> {
    let mut decoder = Decoder::new(Cursor::new(data));
    let decoded = decoder.decode().context("JPEG decode failed")?;
    let info = decoder
        .info()
        .ok_or_else(|| anyhow!("JPEG contains no image info"))?;

    let width = info.width as usize;
    let height = info.height as usize;
    let mut pixels = Vec::with_capacity(width * height);

    match info.pixel_format {
        PixelFormat::RGB24 => {
            if decoded.len() < width * height * 3 {
                return Err(anyhow!(
                    "short RGB buffer: {} bytes for {width}x{height}",
                    decoded.len()
                ));
            }
            pixels.extend(
                decoded
                    .chunks_exact(3)
                    .take(width * height)
                    .map(|p| (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])),
            );
        }
        PixelFormat::L8 => {
            if decoded.len() < width * height {
                return Err(anyhow!(
                    "short luma buffer: {} bytes for {width}x{height}",
                    decoded.len()
                ));
            }
            pixels.extend(
                decoded
                    .iter()
                    .take(width * height)
                    .map(|&v| (u32::from(v) << 16) | (u32::from(v) << 8) | u32::from(v)),
            );
        }
        PixelFormat::L16 => {
            // 16-bit luma: take the high byte.
            if decoded.len() < width * height * 2 {
                return Err(anyhow!(
                    "short luma16 buffer: {} bytes for {width}x{height}",
                    decoded.len()
                ));
            }
            pixels.extend(decoded.chunks_exact(2).take(width * height).map(|p| {
                let v = u32::from(p[1]);
                (v << 16) | (v << 8) | v
            }));
        }
        PixelFormat::CMYK32 => {
            if decoded.len() < width * height * 4 {
                return Err(anyhow!(
                    "short CMYK buffer: {} bytes for {width}x{height}",
                    decoded.len()
                ));
            }
            // Simple CMYK -> RGB. Teleport senders normally produce YCbCr or
            // RGB JPEGs, so this is only a safety net.
            pixels.extend(decoded.chunks_exact(4).take(width * height).map(|p| {
                let c = u32::from(p[0]);
                let m = u32::from(p[1]);
                let y = u32::from(p[2]);
                let k = u32::from(p[3]);
                let r = 255u32.saturating_sub((c + k).min(255));
                let g = 255u32.saturating_sub((m + k).min(255));
                let b = 255u32.saturating_sub((y + k).min(255));
                (r << 16) | (g << 8) | b
            }));
        }
    }

    Ok(Frame {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpeg_encoder::{ColorType, Encoder};

    fn encode_test_jpeg(width: u16, height: u16) -> Vec<u8> {
        // 2x2 RGB image: red, green, blue, white
        let rgb: Vec<u8> = vec![
            255, 0, 0, //
            0, 255, 0, //
            0, 0, 255, //
            255, 255, 255,
        ];
        let mut out = Vec::new();
        let encoder = Encoder::new(&mut out, 90);
        encoder.encode(&rgb, width, height, ColorType::Rgb).unwrap();
        out
    }

    #[test]
    fn decodes_rgb_jpeg() {
        let jpeg = encode_test_jpeg(2, 2);
        let frame = decode_jpeg(&jpeg).unwrap();
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(frame.pixels.len(), 4);
        // JPEG is lossy; check the dominant channels instead of exact values.
        let red = frame.pixels[0];
        assert!(((red >> 16) & 0xff) > 200);
        assert!(((red >> 8) & 0xff) < 80);
        assert!((red & 0xff) < 80);
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode_jpeg(b"not a jpeg").is_err());
    }
}
