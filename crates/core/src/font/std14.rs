//! Substitutes for non-embedded fonts, taken from the system's URW base35
//! set (metric-compatible with the PDF standard 14).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const DIRS: &[&str] = &["/usr/share/fonts/urw-base35", "/usr/share/fonts/type1/urw-base35", "/usr/share/fonts/opentype/urw-base35"];

fn load(file: &str) -> Option<Arc<[u8]>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<[u8]>>>>> = OnceLock::new();
    let c = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = c.lock().unwrap().get(file) {
        return v.clone();
    }
    let data = DIRS.iter().find_map(|d| std::fs::read(format!("{d}/{file}")).ok()).map(Arc::from);
    c.lock().unwrap().insert(file.to_string(), data.clone());
    data
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    Sans,
    Serif,
    Mono,
    Symbol,
    Dingbats,
}

pub struct Substitute {
    pub data: Arc<[u8]>,
    pub family: Family,
}

/// Pick a substitute from a /BaseFont name and descriptor /Flags.
pub fn substitute(base: &str, flags: u32, heavy: bool) -> Option<Substitute> {
    // Strip a subset tag ("ABCDEF+").
    let name = match base.find('+') {
        Some(6) => &base[7..],
        _ => base,
    };
    let lower = name.to_ascii_lowercase().replace([' ', '-', ',', '_'], "");
    let bold = lower.contains("bold") || lower.contains("black") || lower.contains("heavy") || lower.contains("semibold")
        || heavy || flags & (1 << 18) != 0;
    let italic = lower.contains("italic") || lower.contains("oblique") || flags & (1 << 6) != 0;
    let family = if lower.starts_with("symbol") {
        Family::Symbol
    } else if lower.contains("dingbat") {
        Family::Dingbats
    } else if lower.contains("courier") || lower.contains("mono") || lower.contains("consol") || flags & 1 != 0 {
        Family::Mono
    } else if lower.contains("times") || lower.contains("roman") || lower.contains("serif") && !lower.contains("sans")
        || lower.contains("georgia") || lower.contains("garamond") || lower.contains("cambria") || lower.contains("book")
        || (flags & 2 != 0 && !lower.contains("arial") && !lower.contains("helvetica"))
    {
        Family::Serif
    } else {
        Family::Sans
    };
    let file = match family {
        Family::Symbol => "StandardSymbolsPS.otf",
        Family::Dingbats => "D050000L.otf",
        Family::Mono => match (bold, italic) {
            (false, false) => "NimbusMonoPS-Regular.otf",
            (true, false) => "NimbusMonoPS-Bold.otf",
            (false, true) => "NimbusMonoPS-Italic.otf",
            (true, true) => "NimbusMonoPS-BoldItalic.otf",
        },
        Family::Serif => match (bold, italic) {
            (false, false) => "NimbusRoman-Regular.otf",
            (true, false) => "NimbusRoman-Bold.otf",
            (false, true) => "NimbusRoman-Italic.otf",
            (true, true) => "NimbusRoman-BoldItalic.otf",
        },
        Family::Sans => match (bold, italic) {
            (false, false) => "NimbusSans-Regular.otf",
            (true, false) => "NimbusSans-Bold.otf",
            (false, true) => "NimbusSans-Italic.otf",
            (true, true) => "NimbusSans-BoldItalic.otf",
        },
    };
    Some(Substitute { data: load(file)?, family })
}
