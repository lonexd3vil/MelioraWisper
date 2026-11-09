//! Embedded SVG glyphs, tinted at draw time.
//!
//! No remote assets. GPUI's `svg()` element paints nothing on this build, so
//! the glyphs are rasterized by `src/ui/glyph.rs` into bitmaps `gpui::img`
//! paints. The AssetSource impl stays so `with_assets` has a source at all,
//! and so the same bytes serve both paths.

use std::borrow::Cow;

pub const NAMES: &[&str] = &["mic", "check", "x", "clock", "sliders"];

/// The tint a glyph is drawn in. One enum, one hex table: a glyph is never a
/// different colour in two places by accident.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Ink,
    Ink2,
    Ink3,
    Mint,
    Red,
}

impl Tint {
    pub fn hex(self) -> &'static str {
        match self {
            Tint::Ink => "f1f2f7",
            Tint::Ink2 => "b7bac4",
            Tint::Ink3 => "858994",
            Tint::Mint => "8fe3c6",
            Tint::Red => "ff9a9a",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Tint::Ink => "ink",
            Tint::Ink2 => "ink2",
            Tint::Ink3 => "ink3",
            Tint::Mint => "mint",
            Tint::Red => "red",
        }
    }
}

/// The SVG source for one glyph at one tint. `None` for a name that is not in
/// the set — an unknown glyph draws nothing rather than a wrong picture.
pub fn source(name: &str, tint: Tint) -> Option<String> {
    let ink = tint.hex();
    let body = match name {
        "mic" => format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#{ink}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="2.6" width="6" height="11" rx="3"/><path d="M5.6 11.4a6.4 6.4 0 0 0 12.8 0"/><path d="M12 17.8v3.4"/></svg>"##
        ),
        "check" => format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#{ink}" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m5.5 12.5 4.5 4.5 8.5-9.5"/></svg>"##
        ),
        "x" => format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#{ink}" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m6.5 6.5 11 11M17.5 6.5l-11 11"/></svg>"##
        ),
        "clock" => format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#{ink}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.4"/><path d="M12 7.4V12l3 1.9"/></svg>"##
        ),
        // Sliders, not a gear: a toothed ring turns into a sunburst at 15pt,
        // while two rails with knobs read as settings at any size.
        "sliders" => format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#{ink}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3.4 8.4h17.2M3.4 15.6h17.2"/><circle cx="9.4" cy="8.4" r="2.4"/><circle cx="14.6" cy="15.6" r="2.4"/></svg>"##
        ),
        _ => return None,
    };
    Some(body)
}

/// Cache and asset path for one glyph at one tint.
pub fn path(name: &str, tint: Tint) -> String {
    format!("icons/{name}__{}.svg", tint.key())
}

#[derive(Clone)]
pub struct Icons;

impl gpui::AssetSource for Icons {
    /// `icons/<name>.svg` serves the ink tint; the tinted paths the raster
    /// path asks for resolve to the same generator.
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let name = path
            .strip_prefix("icons/")
            .and_then(|rest| rest.strip_suffix(".svg"))
            .unwrap_or(path)
            .split("__")
            .next()
            .unwrap_or("");
        Ok(source(name, Tint::Ink).map(|body| Cow::Owned(body.into_bytes())))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(NAMES.iter().map(|name| path_for(name)).collect())
    }
}

fn path_for(name: &str) -> gpui::SharedString {
    gpui::SharedString::from(format!("icons/{name}.svg"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glyph_carries_its_tint() {
        let mint = source("mic", Tint::Mint).unwrap();
        assert!(mint.contains("8fe3c6"));
        let red = source("x", Tint::Red).unwrap();
        assert!(red.contains("ff9a9a"));
    }

    #[test]
    fn every_name_has_every_tint() {
        for name in NAMES {
            for tint in [Tint::Ink, Tint::Ink2, Tint::Ink3, Tint::Mint, Tint::Red] {
                assert!(
                    source(name, tint).is_some(),
                    "{name} is missing a {} glyph",
                    tint.key()
                );
            }
        }
    }

    #[test]
    fn an_unknown_glyph_is_none_not_a_wrong_picture() {
        assert!(source("sparkles", Tint::Ink).is_none());
    }

    #[test]
    fn the_asset_path_names_the_tint() {
        assert_eq!(path("check", Tint::Mint), "icons/check__mint.svg");
    }
}
