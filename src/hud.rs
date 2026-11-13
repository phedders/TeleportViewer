//! Minimal bitmap-font overlay drawn directly into the softbuffer.
//!
//! Adapted from ndi-viewer's HUD (MIT licensed); the font is from Adafruit GFX.

pub mod font;

use font::{FIRST_ASCII, FONT_5X7, GLYPH_HEIGHT, GLYPH_WIDTH};

pub const WHITE: u32 = 0x00f2_f2f2;
pub const GREY: u32 = 0x00b8_b8b8;
pub const GREEN: u32 = 0x0060_d060;
pub const AMBER: u32 = 0x00f0_c040;
pub const RED: u32 = 0x00e0_5040;
pub const BLACK: u32 = 0x0000_0000;

pub fn text_width(text: &str, scale: usize) -> usize {
    let mut width = 0;
    let mut max_width = 0;
    for ch in text.chars() {
        if ch == '\n' {
            max_width = max_width.max(width);
            width = 0;
        } else {
            width += (GLYPH_WIDTH + 1) * scale;
        }
    }
    max_width.max(width).saturating_sub(scale)
}

pub fn text_height(text: &str, scale: usize) -> usize {
    let lines = text.chars().filter(|&c| c == '\n').count() + 1;
    lines * (GLYPH_HEIGHT + 2) * scale
}

/// Darken a rectangular area, used behind HUD text for readability.
pub fn darken_rect(
    dst: &mut [u32],
    dst_width: usize,
    dst_height: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) {
    let x1 = (x + width).min(dst_width);
    let y1 = (y + height).min(dst_height);
    for row in y.min(dst_height)..y1 {
        for pixel in &mut dst[row * dst_width + x.min(dst_width)..row * dst_width + x1] {
            // 55% black
            let r = ((*pixel >> 16) & 0xff) * 45 / 100;
            let g = ((*pixel >> 8) & 0xff) * 45 / 100;
            let b = (*pixel & 0xff) * 45 / 100;
            *pixel = (r << 16) | (g << 8) | b;
        }
    }
}

/// Draw text with a one-pixel (scaled) drop shadow.
pub fn draw_text(
    dst: &mut [u32],
    dst_width: usize,
    dst_height: usize,
    x: usize,
    y: usize,
    scale: usize,
    text: &str,
    color: u32,
) {
    if scale == 0 {
        return;
    }
    // Shadow first.
    draw_text_raw(
        dst,
        dst_width,
        dst_height,
        x + scale,
        y + scale,
        scale,
        text,
        BLACK,
    );
    draw_text_raw(dst, dst_width, dst_height, x, y, scale, text, color);
}

fn draw_text_raw(
    dst: &mut [u32],
    dst_width: usize,
    dst_height: usize,
    x: usize,
    y: usize,
    scale: usize,
    text: &str,
    color: u32,
) {
    let mut cursor_x = x;
    let mut cursor_y = y;
    let advance = (GLYPH_WIDTH + 1) * scale;
    let line_height = (GLYPH_HEIGHT + 2) * scale;

    for ch in text.chars() {
        if ch == '\n' {
            cursor_x = x;
            cursor_y += line_height;
            continue;
        }
        let index = (ch as usize).wrapping_sub(FIRST_ASCII);
        if index < FONT_5X7.len() {
            let glyph = &FONT_5X7[index];
            for (col, bits) in glyph.iter().enumerate() {
                for row in 0..GLYPH_HEIGHT {
                    if bits & (1 << row) == 0 {
                        continue;
                    }
                    let px = cursor_x + col * scale;
                    let py = cursor_y + row * scale;
                    if px + scale <= dst_width && py + scale <= dst_height {
                        for dy in 0..scale {
                            let base = (py + dy) * dst_width + px;
                            for dx in 0..scale {
                                dst[base + dx] = color;
                            }
                        }
                    }
                }
            }
        }
        cursor_x += advance;
        if cursor_x >= dst_width {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_text() {
        assert_eq!(text_width("AB", 1), 11);
        assert_eq!(text_width("A\nBC", 2), 22);
    }

    #[test]
    fn drawing_stays_in_bounds() {
        let mut dst = vec![0u32; 100 * 50];
        draw_text(&mut dst, 100, 50, 95, 45, 3, "hello world", WHITE);
        darken_rect(&mut dst, 100, 50, 90, 40, 100, 100);
    }
}
