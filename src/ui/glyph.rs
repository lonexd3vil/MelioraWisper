//! Rasterizing the embedded glyph set for `gpui::img`.
//!
//! GPUI's `svg()` element paints nothing on this build, so an icon has to
//! arrive as a bitmap. Each glyph is rendered once per (name, tint, size) at
//! 3× and kept in a small cache; `gpui::img` scales it back down to points.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{img, px, AnyElement, ImageSource, IntoElement, Styled};

use crate::ui::icons::{self, Tint};

#[derive(Default)]
pub struct Glyphs {
    cache: RefCell<HashMap<String, Option<Arc<gpui::RenderImage>>>>,
}

impl Glyphs {
    pub fn new() -> Self {
        Self::default()
    }

    /// One glyph, sized in points. An unknown glyph or a raster failure is an
    /// empty box of the same size, never a stretched or wrong picture.
    pub fn img(&self, name: &str, tint: Tint, size: f32) -> AnyElement {
        let px_size = (size * 3.0).ceil() as u32;
        let key = format!("{}@{px_size}", icons::path(name, tint));
        let cached = self.cache.borrow().get(&key).cloned();
        let image = match cached {
            Some(image) => image,
            None => {
                let rendered =
                    icons::source(name, tint).and_then(|body| rasterize_svg(&body, px_size));
                self.cache.borrow_mut().insert(key, rendered.clone());
                rendered
            }
        };
        match image {
            Some(image) => img(ImageSource::Render(image))
                .w(px(size))
                .h(px(size))
                .flex_shrink_0()
                .into_any_element(),
            None => gpui::div()
                .w(px(size))
                .h(px(size))
                .flex_shrink_0()
                .into_any_element(),
        }
    }
}

/// Rasterize one embedded SVG to a bitmap `gpui::img` can paint. Rendered at
/// 3× the point size so the glyph stays crisp on retina.
fn rasterize_svg(source: &str, px_size: u32) -> Option<Arc<gpui::RenderImage>> {
    let px_size = px_size.max(1);
    let tree =
        resvg::usvg::Tree::from_data(source.as_bytes(), &resvg::usvg::Options::default()).ok()?;
    let bounds = tree.size();
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
        return None;
    }
    let scale = px_size as f32 / bounds.width().max(bounds.height());
    let mut pixmap = resvg::tiny_skia::Pixmap::new(
        ((bounds.width() * scale).ceil() as u32).max(1),
        ((bounds.height() * scale).ceil() as u32).max(1),
    )?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // tiny-skia is premultiplied; the sprite path wants straight alpha.
    let mut rgba = Vec::with_capacity(pixmap.width() as usize * pixmap.height() as usize * 4);
    for pixel in pixmap.pixels() {
        let alpha = pixel.alpha();
        if alpha == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else if alpha == 255 {
            rgba.extend_from_slice(&[pixel.red(), pixel.green(), pixel.blue(), 255]);
        } else {
            let straight =
                |channel: u8| (u16::from(channel) * 255 / u16::from(alpha)).min(255) as u8;
            rgba.extend_from_slice(&[
                straight(pixel.red()),
                straight(pixel.green()),
                straight(pixel.blue()),
                alpha,
            ]);
        }
    }
    let image = image::RgbaImage::from_raw(pixmap.width(), pixmap.height(), rgba)?;
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        image,
    )])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mic_rasterizes_with_visible_pixels() {
        let body = icons::source("mic", Tint::Ink).unwrap();
        let image = rasterize_svg(&body, 42).expect("the mic should rasterize");
        assert!(image
            .as_bytes(0)
            .iter()
            .any(|frame| frame.iter().any(|byte| *byte != 0)));
    }

    #[test]
    fn broken_svg_is_none_not_a_panic() {
        assert!(rasterize_svg("not an svg", 32).is_none());
    }
}
