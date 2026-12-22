//! Glyphs for composite fonts that are not embedded. Their codes number the
//! glyphs of a font we do not have, so each one is taken to Unicode and
//! looked up in a substitute, then in fonts that cover other scripts.

use crate::document::Document;
use crate::object::{Dict, Object};
use crate::parse::Parser;
use parking_lot::Mutex;
use crate::hash::HashMap;
use std::sync::{Arc, OnceLock};

/// Glyph ids from fallback face n carry n + 1 above this bit.
pub const FACE_SHIFT: u32 = 24;

/// Wide-coverage fonts of the common systems, best first.
const FACES: &[&str] = &[
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/google-droid-sans-fonts/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/system/fonts/Roboto-Regular.ttf",
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/DroidSansFallback.ttf",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "C:\\Windows\\Fonts\\msyh.ttc",
    "C:\\Windows\\Fonts\\msgothic.ttc",
    "C:\\Windows\\Fonts\\malgun.ttf",
];

/// Fallback face `i`, read the first time a glyph needs it.
pub fn face(i: usize) -> Option<&'static Arc<[u8]>> {
    static DATA: [OnceLock<Option<Arc<[u8]>>>; FACES.len()] = [const { OnceLock::new() }; FACES.len()];
    DATA.get(i)?.get_or_init(|| std::fs::read(FACES[i]).ok().map(Arc::from)).as_ref()
}

/// Glyph order shared by the classic Windows and Macintosh TrueType fonts,
/// from glyph 98 on (3 to 97 are ASCII).
const MAC_ORDER: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄¤‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇŁłŠšŽž¦ÐðÝýÞþ−×¹²³½¼¾₣ĞğİŞşĆćČčđ";

enum Source {
    /// Codes are UTF-16 already.
    Code,
    /// One character per CID of an Adobe character collection.
    Collection(Arc<Vec<u32>>),
    /// CIDs are glyph numbers of an unknown font.
    Glyphs,
}

pub struct Fallback {
    to_unicode: HashMap<u32, u32>,
    source: Source,
    main: Arc<[u8]>,
    glyphs: Mutex<HashMap<(u32, u32), u32>>,
}

impl Fallback {
    /// `font` is the Type0 dictionary, `cid_font` its descendant.
    pub fn new(doc: &Document, font: &Dict, cid_font: &Dict, main: Arc<[u8]>) -> Fallback {
        let to_unicode = match font.get("ToUnicode").map(|o| doc.resolve(o)) {
            Some(Object::Stream(s)) => doc.decode_stream(&s).map(|d| parse_to_unicode(&d)).unwrap_or_default(),
            _ => HashMap::default(),
        };
        let encoding = font.get("Encoding").map(|o| doc.resolve(o));
        let source = if encoding.as_ref().and_then(|o| o.as_name()).is_some_and(codes_are_unicode) {
            Source::Code
        } else {
            let info = cid_font.get("CIDSystemInfo").map(|o| doc.resolve(o));
            let ordering = info.as_ref().and_then(|o| o.as_dict()).and_then(|d| d.get("Ordering")).map(|o| doc.resolve(o));
            ordering.as_ref().and_then(|o| o.as_str_bytes()).and_then(collection).map_or(Source::Glyphs, Source::Collection)
        };
        Fallback { to_unicode, source, main, glyphs: Default::default() }
    }

    fn unicode(&self, code: u32, cid: u32) -> u32 {
        if let Some(&u) = self.to_unicode.get(&code).filter(|&&u| u > 0) {
            return u;
        }
        match &self.source {
            Source::Code => code,
            Source::Collection(t) => t.get(cid as usize).copied().unwrap_or(0),
            Source::Glyphs => match cid {
                3..=97 => cid + 29,
                98.. => MAC_ORDER.chars().nth(cid as usize - 98).map_or(0, |c| c as u32),
                _ => 0,
            },
        }
    }

    pub fn glyph(&self, code: u32, cid: u32) -> u32 {
        if let Some(&g) = self.glyphs.lock().get(&(code, cid)) {
            return g;
        }
        let g = char::from_u32(self.unicode(code, cid)).filter(|&c| c != '\0').map_or(0, |c| self.find(c));
        self.glyphs.lock().insert((code, cid), g);
        g
    }

    fn find(&self, c: char) -> u32 {
        let look = |d: &[u8]| ttf_parser::Face::parse(d, 0).ok()?.glyph_index(c).map(|g| g.0 as u32).filter(|&g| g != 0);
        if let Some(g) = look(&self.main) {
            return g;
        }
        if c.is_whitespace() {
            return 0;
        }
        (0..FACES.len()).find_map(|i| Some(look(face(i)?)? | (i as u32 + 1) << FACE_SHIFT)).unwrap_or(0)
    }
}

/// Whether the codes of a predefined CMap are UTF-16.
pub(super) fn codes_are_unicode(cmap: &[u8]) -> bool {
    cmap.starts_with(b"Uni") && (cmap.windows(4).any(|w| w == b"UCS2") || cmap.windows(5).any(|w| w == b"UTF16"))
}

/// A folder where the program is.
#[cfg(windows)]
pub(super) fn beside_program(folder: &str) -> Option<String> {
    Some(std::env::current_exe().ok()?.parent()?.join(folder).to_str()?.to_string())
}

/// CID to Unicode for an Adobe collection, from the system's tables.
pub(super) fn collection(ordering: &[u8]) -> Option<Arc<Vec<u32>>> {
    static TABLES: Mutex<Vec<(&'static str, Option<Arc<Vec<u32>>>)>> = Mutex::new(Vec::new());
    let name = ["Japan1", "GB1", "CNS1", "Korea1"].into_iter().find(|n| n.as_bytes() == ordering)?;
    let mut t = TABLES.lock();
    if let Some((_, v)) = t.iter().find(|e| e.0 == name) {
        return v.clone();
    }
    #[cfg(not(windows))]
    let dirs = ["/usr/share/poppler/cidToUnicode", "/usr/local/share/poppler/cidToUnicode"];
    #[cfg(windows)]
    let dirs = beside_program("poppler\\cidToUnicode");
    let v = dirs
        .iter()
        .find_map(|d| std::fs::read_to_string(format!("{d}/Adobe-{name}")).ok())
        .map(|s| Arc::new(s.lines().map(|l| u32::from_str_radix(l.trim(), 16).unwrap_or(0)).collect()));
    t.push((name, v.clone()));
    v
}

/// First character each code stands for.
pub fn parse_to_unicode(data: &[u8]) -> HashMap<u32, u32> {
    let mut map = HashMap::default();
    read_to_unicode(data, &mut |code, u, add| {
        if let Some(c) = char::decode_utf16(u.iter().copied()).next().and_then(|c| c.ok()) {
            map.insert(code, c as u32 + add);
        }
    });
    map
}

/// Give `put` each code, the UTF-16 text it stands for, and what to add to
/// the last character of it.
pub(super) fn read_to_unicode(data: &[u8], put: &mut dyn FnMut(u32, &[u16], u32)) {
    const MAX: usize = 1 << 17;
    let mut count = 0;
    let mut p = Parser::new(data, 0);
    let mut args: Vec<Object> = Vec::new();
    let num = |o: &Object| o.as_str_bytes().map(|b| b.iter().take(4).fold(0u32, |a, &c| a << 8 | c as u32));
    let text = |o: &Object| {
        let b = o.as_str_bytes()?;
        Some(if b.len() == 1 { vec![b[0] as u16] } else { b.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<u16>>() })
    };
    while count < MAX {
        p.skip_ws();
        let Some(c) = p.peek() else { break };
        if matches!(c, b'/' | b'(' | b'<' | b'[') {
            let at = p.pos;
            match p.parse_object(0) {
                Ok(o) => args.push(o),
                Err(_) => p.pos = at + 1,
            }
            continue;
        }
        let t = p.token();
        if t.is_empty() {
            p.pos += 1;
            continue;
        }
        match t {
            b"beginbfchar" | b"beginbfrange" => args.clear(),
            b"endbfchar" => {
                for a in args.as_chunks::<2>().0 {
                    if let (Some(c), Some(u)) = (num(&a[0]), text(&a[1])) {
                        put(c, &u, 0);
                        count += 1;
                    }
                }
                args.clear();
            }
            b"endbfrange" => {
                for a in args.as_chunks::<3>().0 {
                    let (Some(lo), Some(hi)) = (num(&a[0]), num(&a[1])) else { continue };
                    let hi = hi.min(lo.saturating_add(0xffff));
                    if let Some(list) = a[2].as_array() {
                        for (c, o) in (lo..=hi).zip(list) {
                            text(o).map(|u| put(c, &u, 0));
                            count += 1;
                        }
                    } else if let Some(u) = text(&a[2]) {
                        for c in lo..=hi {
                            put(c, &u, c - lo);
                            count += 1;
                        }
                    }
                }
                args.clear();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_unicode_maps() {
        let m = parse_to_unicode(b"/CIDInit /ProcSet findresource begin 1 beginbfchar <0003> <0020> endbfchar 2 beginbfrange <0010> <0012> <0041> <20><21>[<00660069> <D835DC00>] endbfrange end");
        assert_eq!((m[&3], m[&0x11], m[&0x20], m[&0x21]), (32, 66, 'f' as u32, 0x1d400));
        assert_eq!(MAC_ORDER.chars().count(), 258 - 98);
    }
}
