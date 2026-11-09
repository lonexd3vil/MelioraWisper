//! Embedded SVG glyphs: mic, check, history, gear.
//!
//! No remote assets. Icons are checked in as bytes and drawn by GPUI's SVG
//! renderer; the system font covers everything else.

use std::borrow::Cow;

#[derive(Clone)]
pub struct Icons;

impl gpui::AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/mic.svg" => Some(MIC),
            "icons/check.svg" => Some(CHECK),
            "icons/history.svg" => Some(HISTORY),
            "icons/gear.svg" => Some(GEAR),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(vec![])
    }
}

const MIC: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><rect x="12" y="3" width="8" height="14" rx="4" fill="#8fe3c6"/><rect x="9" y="12" width="14" height="8" rx="4" fill="none" stroke="#8fe3c6" stroke-width="2"/><line x1="16" y1="22" x2="16" y2="27" stroke="#8fe3c6" stroke-width="2"/><line x1="11" y1="27" x2="21" y2="27" stroke="#8fe3c6" stroke-width="2"/></svg>"##;

const CHECK: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><polyline points="7,17 14,24 25,9" fill="none" stroke="#8fe3c6" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;

const HISTORY: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><circle cx="16" cy="16" r="11" fill="none" stroke="#b7bac4" stroke-width="2"/><polyline points="16,10 16,16 21,19" fill="none" stroke="#b7bac4" stroke-width="2" stroke-linecap="round"/></svg>"##;

const GEAR: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><circle cx="16" cy="16" r="5" fill="none" stroke="#b7bac4" stroke-width="2"/><circle cx="16" cy="16" r="10" fill="none" stroke="#b7bac4" stroke-width="2" stroke-dasharray="4 3"/></svg>"##;
