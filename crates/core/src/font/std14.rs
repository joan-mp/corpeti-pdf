//! Substitutes for non-embedded fonts, taken from the system's URW base35
//! set (metric-compatible with the PDF standard 14). Windows has none of
//! those, but the fonts the standard ones have the metrics of.

use crate::hash::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(not(windows))]
const DIRS: &[&str] = &["/usr/share/fonts/urw-base35", "/usr/share/fonts/type1/urw-base35", "/usr/share/fonts/opentype/urw-base35"];

fn load(file: &str) -> Option<Arc<[u8]>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<[u8]>>>>> = OnceLock::new();
    let c = CACHE.get_or_init(|| Mutex::new(HashMap::default()));
    if let Some(v) = c.lock().unwrap().get(file) {
        return v.clone();
    }
    #[cfg(not(windows))]
    let data = DIRS.iter().find_map(|d| std::fs::read(format!("{d}/{file}")).ok()).map(Arc::from);
    #[cfg(windows)]
    let data = std::fs::read(format!("{}\\Fonts\\{}", std::env::var("SystemRoot").unwrap_or("C:\\Windows".into()), on_windows(file))).ok().map(Arc::from);
    c.lock().unwrap().insert(file.to_string(), data.clone());
    data
}

/// What Windows has in the place of a font of the URW set.
#[cfg(any(windows, test))]
fn on_windows(file: &str) -> &'static str {
    match file {
        "NimbusSans-Regular.otf" => "arial.ttf",
        "NimbusSans-Bold.otf" => "arialbd.ttf",
        "NimbusSans-Italic.otf" => "ariali.ttf",
        "NimbusSans-BoldItalic.otf" => "arialbi.ttf",
        "NimbusRoman-Regular.otf" => "times.ttf",
        "NimbusRoman-Bold.otf" => "timesbd.ttf",
        "NimbusRoman-Italic.otf" => "timesi.ttf",
        "NimbusRoman-BoldItalic.otf" => "timesbi.ttf",
        "NimbusMonoPS-Regular.otf" => "cour.ttf",
        "NimbusMonoPS-Bold.otf" => "courbd.ttf",
        "NimbusMonoPS-Italic.otf" => "couri.ttf",
        "NimbusMonoPS-BoldItalic.otf" => "courbi.ttf",
        "StandardSymbolsPS.otf" => "symbol.ttf",
        // Has the dingbats of Unicode: see `dingbat`.
        "D050000L.otf" => "seguisym.ttf",
        _ => "arial.ttf",
    }
}

/// The Unicode character of a code of ZapfDingbats, for substitutes that do
/// not know its glyphs by name. Forms draw their check marks with these.
pub fn dingbat(code: u32) -> Option<u32> {
    Some(match code {
        0x20 => 0x20,
        0x25 => 0x260E,
        0x2A => 0x261B,
        0x2B => 0x261E,
        0x48 => 0x2605,
        0x6C => 0x25CF,
        0x6E => 0x25A0,
        0x73 => 0x25B2,
        0x74 => 0x25BC,
        0x75 => 0x25C6,
        0x77 => 0x25D7,
        0x21..=0x7E => code + 0x26E0,
        0xA8 => 0x2663,
        0xA9 => 0x2666,
        0xAA => 0x2665,
        0xAB => 0x2660,
        0xAC..=0xB5 => code - 0xAC + 0x2460,
        0xD5 => 0x2192,
        0xD6 => 0x2194,
        0xD7 => 0x2195,
        0xF0 => return None,
        0xA1..=0xFE => code + 0x26C0,
        _ => return None,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_font_has_one_of_windows() {
        let mut seen = std::collections::HashSet::new();
        for f in ["Sans", "Roman", "MonoPS"] {
            for s in ["Regular", "Bold", "Italic", "BoldItalic"] {
                assert!(seen.insert(on_windows(&format!("Nimbus{f}-{s}.otf"))), "{f} {s}");
            }
        }
        assert!(seen.insert(on_windows("StandardSymbolsPS.otf")) && seen.insert(on_windows("D050000L.otf")));
    }

    #[test]
    fn dingbats_in_unicode() {
        let of = |c: char| dingbat(c as u32).and_then(char::from_u32);
        assert_eq!((of('4'), of('8'), of('l'), of('n'), of('u'), of('H')), (Some('✔'), Some('✘'), Some('●'), Some('■'), Some('◆'), Some('★')));
        assert_eq!((dingbat(0xB6), dingbat(0xD4), dingbat(0xFE), dingbat(0x7F), dingbat(0xF0)), (Some(0x2776), Some(0x2794), Some(0x27BE), None, None));
    }
}
