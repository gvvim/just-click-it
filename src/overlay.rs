//! Coordinate grid drawn over screenshots, so agents can read click positions.

use image::{Rgba, RgbaImage};

const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];
const SCALE: u32 = 2;

fn blend(img: &mut RgbaImage, x: u32, y: u32, c: Rgba<u8>) {
    if x >= img.width() || y >= img.height() {
        return;
    }
    let p = img.get_pixel_mut(x, y);
    let a = c[3] as u32;
    for i in 0..3 {
        p[i] = ((p[i] as u32 * (255 - a) + c[i] as u32 * a) / 255) as u8;
    }
}

fn label(img: &mut RgbaImage, x: u32, y: u32, n: u32) {
    let text = n.to_string();
    let w = text.len() as u32 * 4 * SCALE + SCALE;
    let h = 7 * SCALE;
    for dy in 0..h {
        for dx in 0..w {
            blend(img, x + dx, y + dy, Rgba([0, 0, 0, 200]));
        }
    }
    for (i, ch) in text.bytes().enumerate() {
        let glyph = DIGITS[(ch - b'0') as usize];
        let ox = x + SCALE + i as u32 * 4 * SCALE;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    for sy in 0..SCALE {
                        for sx in 0..SCALE {
                            blend(img, ox + col * SCALE + sx, y + SCALE + row as u32 * SCALE + sy,
                                  Rgba([255, 255, 0, 255]));
                        }
                    }
                }
            }
        }
    }
}

/// Lines every `step` pixels, labelled with their x along the top and y along the left.
pub fn draw_grid(img: &mut RgbaImage, step: u32) {
    let (w, h) = img.dimensions();
    let line = Rgba([255, 0, 255, 90]);
    for x in (step..w).step_by(step as usize) {
        for y in 0..h {
            blend(img, x, y, line);
        }
    }
    for y in (step..h).step_by(step as usize) {
        for x in 0..w {
            blend(img, x, y, line);
        }
    }
    for x in (step..w).step_by(step as usize) {
        label(img, x + 2, 2, x);
    }
    for y in (step..h).step_by(step as usize) {
        label(img, 2, y + 2, y);
    }
}
