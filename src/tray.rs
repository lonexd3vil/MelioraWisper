//! The menu-bar glyph, built at runtime as template coverage.
//!
//! A template image is rendered by the system from its alpha channel alone, so
//! the bundle icon cannot be used here: a full-bleed icon becomes a black
//! square. This draws a mic capsule as alpha coverage at 34pt, antialiased by
//! supersampling, and hands Tauri the raw RGBA.

use tauri::image::Image;

/// The menu-bar glyph, ready for `TrayIconBuilder::icon`.
pub fn image() -> Image<'static> {
    const SIZE: u32 = 34;
    const SAMPLES: u32 = 4;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut covered = 0u32;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / SIZE as f32;
                    let py = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / SIZE as f32;
                    if glyph_sample(px, py) {
                        covered += 1;
                    }
                }
            }
            let alpha = ((covered * 255) / (SAMPLES * SAMPLES)) as u8;
            let index = ((y * SIZE + x) * 4) as usize;
            rgba[index] = 255;
            rgba[index + 1] = 255;
            rgba[index + 2] = 255;
            rgba[index + 3] = alpha;
        }
    }
    Image::new_owned(rgba, SIZE, SIZE)
}

/// One sample of the glyph: a mic capsule centred at (0.5, 0.42) with a stand.
/// Pure so the shape is testable without an image.
fn glyph_sample(px: f32, py: f32) -> bool {
    let head = capsule(px, py, 0.5, 0.28, 0.5, 0.52, 0.10);
    let stand = capsule(px, py, 0.5, 0.52, 0.5, 0.72, 0.03)
        || capsule(px, py, 0.38, 0.72, 0.62, 0.72, 0.03);
    head || stand
}

fn distance(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
}

fn capsule(x: f32, y: f32, x1: f32, y1: f32, x2: f32, y2: f32, radius: f32) -> bool {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq == 0.0 {
        0.0
    } else {
        (((x - x1) * dx + (y - y1) * dy) / length_sq).clamp(0.0, 1.0)
    };
    distance(x, y, x1 + dx * t, y1 + dy * t) <= radius
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glyph_covers_the_capsule_and_leaves_the_corner_empty() {
        assert!(glyph_sample(0.5, 0.40));
        assert!(glyph_sample(0.5, 0.72));
        assert!(!glyph_sample(0.02, 0.02));
        assert!(!glyph_sample(0.98, 0.02));
    }

    #[test]
    fn the_image_is_34_points_square_rgba() {
        let image = image();
        assert_eq!(image.width(), 34);
        assert_eq!(image.height(), 34);
        assert_eq!(image.rgba().len(), 34 * 34 * 4);
    }
}
