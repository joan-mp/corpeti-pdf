//! Adobe Glyph List: glyph name -> Unicode, parsed lazily from the bundled file.

use crate::hash::HashMap;
use std::sync::OnceLock;

static AGL: &str = include_str!("../../data/glyphlist.txt");

fn table() -> &'static HashMap<&'static str, u32> {
    static T: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = HashMap::with_capacity_and_hasher(4500, Default::default());
        for line in AGL.lines() {
            if line.starts_with('#') {
                continue;
            }
            let mut it = line.split(';');
            let (Some(name), Some(cps)) = (it.next(), it.next()) else { continue };
            let first = cps.split(' ').next().unwrap_or("");
            if let Ok(v) = u32::from_str_radix(first, 16) {
                m.insert(name, v);
            }
        }
        m
    })
}

/// Unicode value of a glyph name (AGL, uniXXXX, uXXXX[XX], and name.suffix forms).
pub fn name_to_unicode(name: &str) -> Option<u32> {
    let base = name.split('.').next().unwrap_or(name);
    let base = base.split('_').next().unwrap_or(base);
    if let Some(&v) = table().get(base) {
        return Some(v);
    }
    if let Some(h) = base.strip_prefix("uni") {
        if h.len() >= 4 {
            return u32::from_str_radix(&h[..4], 16).ok();
        }
    }
    if let Some(h) = base.strip_prefix('u') {
        if (4..=6).contains(&h.len()) {
            return u32::from_str_radix(h, 16).ok();
        }
    }
    // Some producers use gXX / cidXX / aXX style names: no Unicode.
    None
}
