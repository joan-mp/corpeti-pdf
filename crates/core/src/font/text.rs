//! What the codes of a font say.

use super::{fallback, glyphlist, Char, Font, Kind, Program};
use crate::document::Document;
use crate::object::Object;
use crate::hash::HashMap;
use std::sync::Arc;

pub(super) struct CodeText {
    /// From the font's own table.
    told: HashMap<u32, Box<str>>,
    /// The codes of a composite font are UTF-16.
    unicode: bool,
    /// Character of each CID of a known collection.
    cids: Option<Arc<Vec<u32>>>,
    /// Character of each glyph, from the font program.
    glyphs: HashMap<u32, char>,
}

impl CodeText {
    fn new(f: &Font, doc: &Document) -> CodeText {
        let mut told = HashMap::default();
        if let Some(Object::Stream(s)) = f.dict.get("ToUnicode").map(|o| doc.resolve(o)) {
            if let Ok(d) = doc.decode_stream(&s) {
                fallback::read_to_unicode(&d, &mut |code, u, add| {
                    let mut t = String::from_utf16_lossy(u);
                    if add > 0 {
                        let last = t.pop().and_then(|c| char::from_u32(c as u32 + add));
                        t.extend(last);
                    }
                    t.retain(|c| c != '\0' && c != '\u{fffd}');
                    if !t.is_empty() {
                        told.insert(code, t.into_boxed_str());
                    }
                });
            }
        }
        let (mut unicode, mut cids) = (false, None);
        if f.kind == Kind::Composite {
            unicode = f.dict.get("Encoding").map(|o| doc.resolve(o)).as_ref().and_then(|o| o.as_name()).is_some_and(fallback::codes_are_unicode);
            let ordering = (|| {
                let below = doc.resolve(doc.resolve(f.dict.get("DescendantFonts")?).as_array()?.first()?);
                let info = doc.resolve(below.as_dict()?.get("CIDSystemInfo")?);
                Some(doc.resolve(info.as_dict()?.get("Ordering")?).as_str_bytes()?.to_vec())
            })();
            cids = ordering.and_then(|o| fallback::collection(&o));
        }
        let mut glyphs = HashMap::default();
        // Only of use where nothing better is known.
        if told.is_empty() && !unicode && cids.is_none() {
            if let Program::Sfnt(d) = &f.program {
                // By asking for each character: a broken table may claim them all.
                let cmap = ttf_parser::Face::parse(d, 0).ok().and_then(|f| f.tables().cmap);
                if let Some(t) = cmap.and_then(|c| c.subtables.into_iter().find(|t| t.is_unicode())) {
                    for c in ('\u{20}'..='\u{ffff}').chain('\u{1d400}'..='\u{1d7ff}') {
                        if let Some(g) = t.glyph_index(c as u32).filter(|g| g.0 != 0) {
                            glyphs.entry(g.0 as u32).or_insert(c);
                        }
                    }
                }
            }
        }
        CodeText { told, unicode, cids, glyphs }
    }
}

impl Font {
    /// Append what a character says; nothing if it can't be known.
    pub fn text_of(&self, doc: &Document, ch: &Char, out: &mut String) {
        let t = self.text.get_or_init(|| CodeText::new(self, doc));
        if let Some(s) = t.told.get(&ch.code) {
            return s.chars().for_each(|c| plain(c, out));
        }
        let glyph = || t.glyphs.get(&ch.glyph).copied();
        let c = if self.kind == Kind::Composite {
            let cid = || t.cids.as_ref()?.get(ch.cid as usize).copied().filter(|&u| u > 0).and_then(char::from_u32);
            if t.unicode { char::from_u32(ch.code) } else { cid() }.or_else(glyph)
        } else {
            let name = self.code_name.get(ch.code as usize).and_then(|n| n.as_deref());
            name.and_then(glyphlist::name_to_unicode).and_then(char::from_u32).or_else(glyph).or_else(|| char::from_u32(ch.code).filter(|c| !c.is_control()))
        };
        if let Some(c) = c {
            plain(c, out);
        }
    }
}

/// Ligatures as the letters they join.
fn plain(c: char, out: &mut String) {
    match c {
        '\u{fb00}' => out.push_str("ff"),
        '\u{fb01}' => out.push_str("fi"),
        '\u{fb02}' => out.push_str("fl"),
        '\u{fb03}' => out.push_str("ffi"),
        '\u{fb04}' => out.push_str("ffl"),
        '\u{fb05}' | '\u{fb06}' => out.push_str("st"),
        '\u{a0}' => out.push(' '),
        c if c.is_control() && c != '\t' => {}
        c => out.push(c),
    }
}
