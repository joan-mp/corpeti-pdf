//! Fonts: map character codes to glyph outlines and advances.

pub mod cff;
pub mod cmap;
pub mod encodings;
pub mod glyphlist;
mod fallback;
mod text;
pub mod std14;
pub mod type1;

use crate::document::Document;
use crate::geom::Matrix;
use crate::object::{Dict, Object};
use cmap::CMap;
use parking_lot::Mutex;
use crate::hash::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tiny_skia::{Path, PathBuilder};

pub enum Program {
    None,
    /// TrueType or OpenType (incl. CFF-flavoured OpenType).
    Sfnt(Arc<[u8]>),
    /// Bare CFF (FontFile3 /Type1C or /CIDFontType0C).
    Cff(Arc<[u8]>),
    Type1(Arc<type1::Type1Font>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Simple,
    Type3,
    Composite,
}

pub struct Type3 {
    pub matrix: Matrix,
    pub procs: Arc<Dict>,
    pub resources: Option<Arc<Dict>>,
    pub names: Vec<Option<String>>,
}

/// A glyph reference: index into the font program (gid), or for Type 1 /
/// Type 3 programs the code (names are looked up through the encoding).
pub type GlyphId = u32;

pub struct Font {
    /// Process-unique id (cache keys).
    pub uid: u64,
    pub name: String,
    pub kind: Kind,
    program: Program,
    /// Glyph space -> text space.
    pub matrix: Matrix,
    /// Simple fonts: glyph per code, and the glyph name per code.
    code_gid: Vec<AtomicU32>,
    /// How to find the glyph of a code in a TrueType font, left for when it
    /// is asked for (`code_gid` is then `LATER`).
    sfnt: Option<SfntCodes>,
    code_name: Vec<Option<String>>,
    /// Simple fonts: advance per code in text space (already /1000 or * FontMatrix).
    widths: Vec<f64>,
    has_widths: Vec<bool>,
    /// Composite fonts.
    cmap: Option<Arc<CMap>>,
    cid_to_gid: Option<Vec<u16>>,
    cid_widths: Vec<(u32, u32, f64)>,
    default_width: f64,
    pub vertical: bool,
    /// Vertical writing: default position and advance, and those of
    /// (first cid, last cid, advance, position x, y), in ems.
    dw2: (f64, f64),
    w2: Vec<(u32, u32, f64, f64, f64)>,
    /// Per code: horizontal scale that fits a substitute to its width.
    squeeze: Vec<f32>,
    pub type3: Option<Type3>,
    /// How far its letters go below and above the line, in text space. That
    /// is in ems, but the em of a Type 3 font can be anything.
    pub extent: (f64, f64),
    cache: Mutex<HashMap<u32, Option<Arc<Path>>>>,
    cff_cid_to_gid: Option<HashMap<u16, u16>>,
    /// Parsed CFF charstrings (bare CFF or the CFF table of an OpenType font).
    cff: Option<Arc<cff::Cff>>,
    /// Set when a composite font is not embedded.
    fallback: Option<fallback::Fallback>,
    /// What it was loaded from, and the text of its codes once asked for.
    dict: Dict,
    text: std::sync::OnceLock<text::CodeText>,
}

const LATER: u32 = u32::MAX;

struct SfntCodes {
    symbolic: bool,
    explicit: bool,
    is_cff: bool,
    /// It stands in for ZapfDingbats.
    dingbats: bool,
}

/// One decoded character.
#[derive(Clone, Copy, Debug)]
pub struct Char {
    pub code: u32,
    pub cid: u32,
    pub glyph: GlyphId,
    /// Horizontal advance in text space units (before font size).
    pub width: f64,
    /// Single-byte code 32: word spacing applies.
    pub is_space: bool,
}

struct OutlineSink(PathBuilder);

impl ttf_parser::OutlineBuilder for OutlineSink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y)
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y)
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y)
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y)
    }
    fn close(&mut self) {
        self.0.close()
    }
}

fn stream_bytes(doc: &Document, o: Option<&Object>) -> Option<Vec<u8>> {
    let o = doc.resolve(o?);
    let s = o.as_stream()?;
    doc.decode_stream(s).ok()
}

/// Our own CFF engine for a program, if it has CFF charstrings.
fn parse_cff(p: &Program) -> Option<Arc<cff::Cff>> {
    match p {
        Program::Cff(d) => cff::Cff::parse(d.clone()).map(Arc::new),
        Program::Sfnt(d) => {
            let face = ttf_parser::Face::parse(d, 0).ok()?;
            let raw = face.raw_face().table(ttf_parser::Tag::from_bytes(b"CFF "))?;
            cff::Cff::parse(Arc::from(raw)).map(Arc::new)
        }
        _ => None,
    }
}

fn is_sfnt(d: &[u8]) -> bool {
    d.len() > 4 && (d[..4] == [0, 1, 0, 0] || &d[..4] == b"true" || &d[..4] == b"OTTO" || &d[..4] == b"ttcf")
}

impl Font {
    pub fn load(doc: &Document, dict: &Dict) -> Option<Font> {
        let r = |d: &Dict, k: &str| d.get(k).map(|o| doc.resolve(o));
        let subtype = r(dict, "Subtype").and_then(|o| o.as_name().map(|n| n.to_vec())).unwrap_or_default();
        let base = r(dict, "BaseFont").and_then(|o| o.as_name().map(|n| String::from_utf8_lossy(n).into_owned())).unwrap_or_default();
        let mut f = match subtype.as_slice() {
            b"Type0" => Self::load_type0(doc, dict, base),
            b"Type3" => Self::load_type3(doc, dict, base),
            _ => Self::load_simple(doc, dict, base, &subtype),
        }?;
        f.dict = dict.clone();
        Some(f)
    }

    fn blank(name: String, kind: Kind) -> Font {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Font {
            uid: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            name,
            kind,
            program: Program::None,
            matrix: Matrix::scale(0.001, 0.001),
            code_gid: (0..256).map(|_| AtomicU32::new(0)).collect(),
            sfnt: None,
            code_name: vec![None; 256],
            widths: vec![0.0; 256],
            has_widths: vec![false; 256],
            cmap: None,
            cid_to_gid: None,
            cid_widths: Vec::new(),
            default_width: 1.0,
            vertical: false,
            dw2: (0.88, -1.0),
            w2: Vec::new(),
            squeeze: Vec::new(),
            type3: None,
            cache: Mutex::new(HashMap::default()),
            cff_cid_to_gid: None,
            cff: None,
            fallback: None,
            dict: Dict::new(),
            extent: (-0.22, 0.78),
            text: Default::default(),
        }
    }

    /// Load the embedded program (or a substitute) from a font descriptor.
    fn load_program(doc: &Document, desc: Option<&Dict>, base: &str) -> (Program, Option<std14::Family>) {
        if let Some(fd) = desc {
            let usable = |d: &[u8]| ttf_parser::Face::parse(d, 0).is_ok();
            if let Some(d) = stream_bytes(doc, fd.get("FontFile2")).map(sort_glyphs).filter(|d| usable(d)) {
                return (Program::Sfnt(Arc::from(d)), None);
            }
            if let Some(o) = fd.get("FontFile3") {
                let so = doc.resolve(o);
                let sub = so.as_dict().and_then(|d| d.name("Subtype")).map(|n| n.to_vec());
                if let Some(d) = stream_bytes(doc, Some(o)) {
                    if (sub.as_deref() == Some(b"OpenType") || is_sfnt(&d)) && usable(&d) {
                        return (Program::Sfnt(Arc::from(d)), None);
                    }
                    if ttf_parser::cff::Table::parse(&d).is_some() {
                        return (Program::Cff(Arc::from(d)), None);
                    }
                }
            }
            if let Some(d) = stream_bytes(doc, fd.get("FontFile")) {
                if is_sfnt(&d) {
                    return (Program::Sfnt(Arc::from(d)), None);
                }
                if d.first() == Some(&1) && d.get(1) == Some(&0) {
                    return (Program::Cff(Arc::from(d)), None);
                }
                if let Some(t1) = type1::Type1Font::parse(&d) {
                    return (Program::Type1(Arc::new(t1)), None);
                }
            }
        }
        let flags = desc.and_then(|d| d.get("Flags")).and_then(|o| doc.resolve(o).as_i64()).unwrap_or(0) as u32;
        let num = |k: &str| desc.and_then(|d| d.get(k)).and_then(|o| doc.resolve(o).as_f64()).unwrap_or(0.0);
        match std14::substitute(base, flags, num("StemV") >= 150.0 || num("FontWeight") >= 600.0) {
            Some(s) => (Program::Sfnt(s.data), Some(s.family)),
            None => (Program::None, None),
        }
    }

    fn load_simple(doc: &Document, dict: &Dict, base: String, _subtype: &[u8]) -> Option<Font> {
        let mut f = Font::blank(base.clone(), Kind::Simple);
        let desc = dict.get("FontDescriptor").map(|o| doc.resolve(o));
        let desc = desc.as_ref().and_then(|o| o.as_dict());
        let (program, subst) = Self::load_program(doc, desc, &base);
        f.program = program;
        f.cff = parse_cff(&f.program);
        let flags = desc.and_then(|d| d.get("Flags")).and_then(|o| doc.resolve(o).as_i64()).unwrap_or(0) as u32;
        let symbolic = flags & 4 != 0 || matches!(subst, Some(std14::Family::Symbol) | Some(std14::Family::Dingbats));

        // Font matrix and outline scale.
        match &f.program {
            Program::Sfnt(d) => {
                if let Ok(face) = ttf_parser::Face::parse(d, 0) {
                    let upem = face.units_per_em().max(1) as f64;
                    f.matrix = Matrix::scale(1.0 / upem, 1.0 / upem);
                }
            }
            Program::Cff(d) => {
                if let Some(m) = f.cff.as_ref().map(|c| c.matrix) {
                    f.matrix = Matrix::new(m[0], m[1], m[2], m[3], m[4], m[5]);
                } else if let Some(t) = ttf_parser::cff::Table::parse(d) {
                    let m = t.matrix();
                    f.matrix = Matrix::new(m.sx as f64, m.ky as f64, m.kx as f64, m.sy as f64, m.tx as f64, m.ty as f64);
                }
            }
            Program::Type1(t) => {
                f.matrix = Matrix::from_slice(&t.matrix).unwrap_or(Matrix::scale(0.001, 0.001));
            }
            Program::None => {}
        }

        // Encoding -> glyph names.
        let enc = dict.get("Encoding").map(|o| doc.resolve(o));
        let mut names: Vec<Option<String>> = vec![None; 256];
        let mut has_explicit = false;
        let base_table = |n: &[u8]| -> Option<&'static [Option<&'static str>; 256]> {
            match n {
                b"WinAnsiEncoding" => Some(&encodings::WIN_ANSI),
                b"MacRomanEncoding" => Some(&encodings::MAC_ROMAN),
                b"StandardEncoding" => Some(&encodings::STANDARD),
                b"MacExpertEncoding" => Some(&encodings::STANDARD),
                _ => None,
            }
        };
        let builtin: Vec<Option<String>> = match (&f.program, subst) {
            (Program::Type1(t), _) => t.encoding.clone(),
            (_, Some(std14::Family::Symbol)) => encodings::SYMBOL.iter().map(|n| n.map(String::from)).collect(),
            (_, Some(std14::Family::Dingbats)) => encodings::ZAPF_DINGBATS.iter().map(|n| n.map(String::from)).collect(),
            _ => {
                if symbolic && matches!(f.program, Program::Sfnt(_)) {
                    vec![None; 256]
                } else {
                    encodings::STANDARD.iter().map(|n| n.map(String::from)).collect()
                }
            }
        };
        match enc.as_ref() {
            Some(Object::Name(n)) => {
                if let Some(t) = base_table(n.as_bytes()) {
                    has_explicit = true;
                    for i in 0..256 {
                        names[i] = t[i].map(String::from);
                    }
                } else {
                    names = builtin.clone();
                }
            }
            Some(Object::Dict(d)) => {
                match d.get("BaseEncoding").and_then(|o| o.as_name()).and_then(base_table) {
                    Some(t) => {
                        has_explicit = true;
                        for i in 0..256 {
                            names[i] = t[i].map(String::from);
                        }
                    }
                    None => names = builtin.clone(),
                }
                if let Some(diffs) = d.get("Differences").map(|o| doc.resolve(o)) {
                    if let Some(a) = diffs.as_array() {
                        let mut code = 0usize;
                        for item in a.iter() {
                            match doc.resolve(item) {
                                Object::Int(i) => code = i.max(0) as usize,
                                Object::Real(r) => code = r.max(0.0) as usize,
                                Object::Name(n) => {
                                    if code < 256 {
                                        names[code] = Some(n.as_str().to_string());
                                        has_explicit = true;
                                    }
                                    code += 1;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            _ => names = builtin.clone(),
        }

        // Glyph ids.
        match &f.program {
            Program::Sfnt(d) => {
                if let Ok(face) = ttf_parser::Face::parse(d, 0) {
                    let is_cff = face.tables().cff.is_some();
                    f.sfnt = Some(SfntCodes { symbolic, explicit: has_explicit, is_cff, dingbats: subst == Some(std14::Family::Dingbats) });
                    f.code_gid.fill_with(|| AtomicU32::new(LATER));
                }
            }
            Program::Cff(d) => {
                if let Some(t) = ttf_parser::cff::Table::parse(d) {
                    // Built from the glyphs: lookup by name does not know
                    // the predefined charsets.
                    let gids: HashMap<&str, u32> = (0..t.number_of_glyphs()).rev().filter_map(|g| Some((t.glyph_name(ttf_parser::GlyphId(g))?, g as u32))).collect();
                    for code in 0..256usize {
                        let by_name = names[code].as_deref().and_then(|n| gids.get(n).copied());
                        let by_code = t.glyph_index(code as u8).map(|g| g.0 as u32);
                        f.code_gid[code] = if has_explicit { by_name.or(by_code) } else { by_code.or(by_name) }.unwrap_or(0).into();
                    }
                }
            }
            _ => {}
        }
        f.code_name = names;

        // Widths.
        let first = dict.get("FirstChar").map(|o| doc.resolve(o)).and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
        let missing = desc.and_then(|d| d.get("MissingWidth")).and_then(|o| doc.resolve(o).as_f64());
        if let Some(Object::Array(w)) = dict.get("Widths").map(|o| doc.resolve(o)) {
            for (i, wo) in w.iter().enumerate() {
                let c = first + i;
                if c < 256 {
                    if let Some(v) = doc.resolve(wo).as_f64() {
                        f.widths[c] = v / 1000.0;
                        f.has_widths[c] = true;
                    }
                }
            }
        }
        let any = f.widths.iter().any(|&w| w > 0.0);
        if any && subst.is_some() {
            f.squeeze = (0..256)
                .map(|c| match f.program_advance(c as u32) {
                    Some(adv) if f.has_widths[c] && f.widths[c] > 0.0 && f.widths[c] < adv * 0.98 => (f.widths[c] / adv).max(0.3) as f32,
                    _ => 1.0,
                })
                .collect();
        }
        for c in 0..256 {
            if !f.has_widths[c] {
                if any {
                    f.widths[c] = missing.unwrap_or(0.0) / 1000.0;
                } else if let Some(adv) = f.program_advance(c as u32) {
                    f.widths[c] = adv;
                }
            }
        }
        Some(f)
    }

    fn load_type3(doc: &Document, dict: &Dict, base: String) -> Option<Font> {
        let mut f = Font::blank(base, Kind::Type3);
        let r = |k: &str| dict.get(k).map(|o| doc.resolve(o));
        let m = r("FontMatrix").and_then(|o| o.f64_array()).and_then(|v| Matrix::from_slice(&v)).unwrap_or(Matrix::scale(0.001, 0.001));
        f.matrix = m;
        let procs = match r("CharProcs") {
            Some(Object::Dict(d)) => d,
            _ => return None,
        };
        let resources = match r("Resources") {
            Some(Object::Dict(d)) => Some(d),
            _ => None,
        };
        let mut names: Vec<Option<String>> = vec![None; 256];
        if let Some(Object::Dict(e)) = r("Encoding") {
            if let Some(Object::Array(a)) = e.get("Differences").map(|o| doc.resolve(o)) {
                let mut code = 0usize;
                for item in a.iter() {
                    match doc.resolve(item) {
                        Object::Int(i) => code = i.max(0) as usize,
                        Object::Name(n) => {
                            if code < 256 {
                                names[code] = Some(n.as_str().to_string());
                            }
                            code += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
        let first = r("FirstChar").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
        if let Some(Object::Array(w)) = r("Widths") {
            for (i, wo) in w.iter().enumerate() {
                let c = first + i;
                if c < 256 {
                    if let Some(v) = doc.resolve(wo).as_f64() {
                        // Widths are in glyph space: map through the font matrix.
                        f.widths[c] = m.apply_vec(v, 0.0).0;
                        f.has_widths[c] = true;
                    }
                }
            }
        }
        let wide = f.widths.iter().fold(0.0f64, |a, w| a.max(w.abs()));
        let bbox = r("FontBBox").and_then(|o| o.f64_array()).and_then(|v| crate::Rect::from_slice(&v)).map(|b| m.transform_rect(&b));
        f.extent = match bbox {
            // Often left empty, or wrong.
            Some(b) if b.height() > 0.3 * wide && b.height() < 6.0 * wide => (b.y0, b.y1),
            _ if wide > 0.0 && m.d < 0.0 => (-0.94 * wide, 0.26 * wide),
            _ if wide > 0.0 => (-0.26 * wide, 0.94 * wide),
            _ => f.extent,
        };
        f.type3 = Some(Type3 { matrix: m, procs, resources, names: names.clone() });
        f.code_name = names;
        Some(f)
    }

    fn load_type0(doc: &Document, dict: &Dict, base: String) -> Option<Font> {
        let mut f = Font::blank(base.clone(), Kind::Composite);
        let r = |d: &Dict, k: &str| d.get(k).map(|o| doc.resolve(o));
        let cmap = match r(dict, "Encoding") {
            Some(Object::Name(n)) => CMap::predefined(n.as_str()).unwrap_or_else(|| CMap::identity(n.as_str().ends_with("-V"))),
            Some(Object::Stream(s)) => {
                let data = doc.decode_stream(&s).ok()?;
                let mut cm = CMap::parse(&data, 0);
                if let Some(Object::Name(u)) = s.dict.get("UseCMap").map(|o| doc.resolve(o)) {
                    if let Some(p) = CMap::predefined(u.as_str()) {
                        cm.ranges.extend(p.ranges);
                        cm.ranges.sort_by_key(|r| r.0);
                        if cm.codespace.is_empty() {
                            cm.codespace = p.codespace;
                        }
                    }
                }
                cm
            }
            _ => CMap::identity(false),
        };
        f.vertical = cmap.vertical;
        f.cmap = Some(Arc::new(cmap));
        let desc_fonts = r(dict, "DescendantFonts")?;
        let cid_font = doc.resolve(desc_fonts.as_array()?.first()?);
        let cd = cid_font.as_dict()?;
        let fd = r(cd, "FontDescriptor");
        let (program, subst) = Self::load_program(doc, fd.as_ref().and_then(|o| o.as_dict()), &base);
        if let (Program::Sfnt(d), Some(_)) = (&program, subst) {
            f.fallback = Some(fallback::Fallback::new(doc, dict, cd, d.clone()));
        }
        f.program = program;
        f.cff = parse_cff(&f.program);
        match &f.program {
            Program::Sfnt(d) => {
                if let Ok(face) = ttf_parser::Face::parse(d, 0) {
                    let upem = face.units_per_em().max(1) as f64;
                    f.matrix = Matrix::scale(1.0 / upem, 1.0 / upem);
                    if face.tables().cff.is_some() {
                        // CID-keyed OpenType CFF: map CIDs via the charset.
                        if let Some(raw) = face.raw_face().table(ttf_parser::Tag::from_bytes(b"CFF ")) {
                            f.cff_cid_to_gid = cff_cid_map(raw);
                        }
                    }
                }
            }
            Program::Cff(d) => {
                if let Some(m) = f.cff.as_ref().map(|c| c.matrix) {
                    f.matrix = Matrix::new(m[0], m[1], m[2], m[3], m[4], m[5]);
                } else if let Some(t) = ttf_parser::cff::Table::parse(d) {
                    let m = t.matrix();
                    f.matrix = Matrix::new(m.sx as f64, m.ky as f64, m.kx as f64, m.sy as f64, m.tx as f64, m.ty as f64);
                }
                f.cff_cid_to_gid = cff_cid_map(d);
            }
            _ => {}
        }
        match r(cd, "CIDToGIDMap") {
            Some(Object::Stream(s)) => {
                let d = doc.decode_stream(&s).ok()?;
                f.cid_to_gid = Some(d.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect());
            }
            _ => {}
        }
        let nums = |o: &Object| o.as_f64().map(|v| v / 1000.0);
        if let Some([y, w]) = r(cd, "DW2").and_then(|o| o.f64_array()).as_deref() {
            f.dw2 = (y / 1000.0, w / 1000.0);
        }
        if let Some(Object::Array(w)) = r(cd, "W2") {
            let items: Vec<Object> = w.iter().map(|o| doc.resolve(o)).collect();
            let mut i = 0;
            while let Some(c0) = items.get(i).and_then(|o| o.as_i64()) {
                if let Some(Object::Array(v)) = items.get(i + 1) {
                    let v: Vec<f64> = v.iter().filter_map(|o| nums(&doc.resolve(o))).collect();
                    for (k, v) in v.chunks_exact(3).enumerate() {
                        let c = (c0 as u32).saturating_add(k as u32);
                        f.w2.push((c, c, v[0], v[1], v[2]));
                    }
                    i += 2;
                } else {
                    let v: Vec<f64> = items.iter().skip(i + 2).take(3).filter_map(nums).collect();
                    if let (Some(c1), &[w, x, y]) = (items.get(i + 1).and_then(|o| o.as_i64()), &v[..]) {
                        f.w2.push((c0 as u32, c1 as u32, w, x, y));
                    }
                    i += 5;
                }
            }
        }
        f.default_width = r(cd, "DW").and_then(|o| o.as_f64()).unwrap_or(1000.0) / 1000.0;
        if let Some(Object::Array(w)) = r(cd, "W") {
            let items: Vec<Object> = w.iter().map(|o| doc.resolve(o)).collect();
            let mut i = 0;
            while i < items.len() {
                let Some(c0) = items[i].as_i64() else {
                    i += 1;
                    continue;
                };
                match items.get(i + 1) {
                    Some(Object::Array(ws)) => {
                        for (k, wv) in ws.iter().enumerate() {
                            if let Some(v) = doc.resolve(wv).as_f64() {
                                let c = (c0 as u32).saturating_add(k as u32);
                                f.cid_widths.push((c, c, v / 1000.0));
                            }
                        }
                        i += 2;
                    }
                    Some(o) => {
                        if let (Some(c1), Some(v)) = (o.as_i64(), items.get(i + 2).and_then(|x| x.as_f64())) {
                            f.cid_widths.push((c0 as u32, c1 as u32, v / 1000.0));
                        }
                        i += 3;
                    }
                    None => break,
                }
            }
            f.cid_widths.sort_by_key(|w| w.0);
        }
        Some(f)
    }

    fn program_advance(&self, code: u32) -> Option<f64> {
        match &self.program {
            Program::Sfnt(d) => {
                let face = ttf_parser::Face::parse(d, 0).ok()?;
                let adv = face.glyph_hor_advance(ttf_parser::GlyphId(self.gid(code)? as u16))?;
                Some(self.matrix.apply_vec(adv as f64, 0.0).0)
            }
            Program::Cff(_) => {
                let c = self.cff.as_ref()?;
                let mut pb = PathBuilder::new();
                let w = c.outline(self.gid(code)?, &mut pb, &|_| None)?;
                Some(self.matrix.apply_vec(w, 0.0).0)
            }
            Program::Type1(t) => {
                let name = self.code_name.get(code as usize)?.as_deref()?;
                let (_, w) = t.outline(name)?;
                Some(self.matrix.apply_vec(w, 0.0).0)
            }
            Program::None => None,
        }
    }

    /// Decode the next character of a string.
    #[inline]
    pub fn next_char(&self, s: &[u8], pos: &mut usize) -> Char {
        if let Some(cm) = &self.cmap {
            let one_byte = cm.codespace.iter().all(|c| c.0 == 1);
            let (code, cid) = cm.decode(s, pos);
            let width = self.cid_width(cid);
            let glyph = match &self.fallback {
                Some(b) => b.glyph(code, cid),
                None => self.cid_glyph(cid),
            };
            return Char { code, cid, glyph, width, is_space: one_byte && code == 32 };
        }
        let code = s[*pos] as u32;
        *pos += 1;
        let glyph = if self.kind == Kind::Simple { self.gid(code).unwrap_or(0) } else { code };
        Char { code, cid: code, glyph, width: self.widths[code as usize], is_space: code == 32 }
    }

    /// Advance (negative: downwards) and position vector in vertical writing.
    pub fn vertical_metrics(&self, cid: u32, width: f64) -> (f64, f64, f64) {
        match self.w2.iter().find(|w| cid >= w.0 && cid <= w.1) {
            Some(&(_, _, w, x, y)) => (w, x, y),
            None => (self.dw2.1, width / 2.0, self.dw2.0),
        }
    }

    /// Horizontal scale for drawing a character of a simple font.
    #[inline]
    /// Glyph of a code of a simple font.
    fn gid(&self, code: u32) -> Option<u32> {
        let slot = self.code_gid.get(code as usize)?;
        let g = slot.load(Ordering::Relaxed);
        if g != LATER {
            return Some(g);
        }
        let Program::Sfnt(d) = &self.program else { return None };
        let face = ttf_parser::Face::parse(d, 0).ok()?;
        let g = sfnt_glyph(&face, code, self.code_name[code as usize].as_deref(), self.sfnt.as_ref()?);
        slot.store(g, Ordering::Relaxed);
        Some(g)
    }

    /// The most that [`Font::squeeze`] gives.
    pub fn widest(&self) -> f64 {
        self.squeeze.iter().fold(1.0, |m, &s| s.max(m)) as f64
    }

    pub fn squeeze(&self, code: u32) -> f64 {
        self.squeeze.get(code as usize).map_or(1.0, |&s| s as f64)
    }

    fn cid_width(&self, cid: u32) -> f64 {
        let i = self.cid_widths.partition_point(|w| w.0 <= cid);
        if i > 0 {
            let (a, b, w) = self.cid_widths[i - 1];
            if cid >= a && cid <= b {
                return w;
            }
            // Overlapping ranges: scan back a little.
            for &(a, b, w) in self.cid_widths[..i - 1].iter().rev().take(8) {
                if cid >= a && cid <= b {
                    return w;
                }
            }
        }
        self.default_width
    }

    fn cid_glyph(&self, cid: u32) -> u32 {
        if let Some(m) = &self.cid_to_gid {
            return m.get(cid as usize).copied().unwrap_or(0) as u32;
        }
        if let Some(m) = &self.cff_cid_to_gid {
            return m.get(&(cid as u16)).copied().unwrap_or(0) as u32;
        }
        cid
    }

    /// Debug: compare our CFF engine with ttf-parser on every glyph.
    /// Returns (glyphs, equal bounds, differing, only-ours, only-theirs).
    pub fn cff_selfcheck(&self) -> Option<(u32, u32, u32, u32, u32)> {
        let c = self.cff.as_ref()?;
        let (mut eq, mut diff, mut ours, mut theirs) = (0, 0, 0, 0);
        for g in 0..c.num_glyphs() {
            let mut pb = PathBuilder::new();
            let a = c.outline(g, &mut pb, &|code| encodings::STANDARD[code as usize].and_then(|n| self.cff_gid_by_name(n))).and_then(|_| pb.finish()).map(|p| p.bounds());
            let mut sink = OutlineSink(PathBuilder::new());
            let b = match &self.program {
                Program::Cff(d) => ttf_parser::cff::Table::parse(d).and_then(|t| t.outline(ttf_parser::GlyphId(g as u16), &mut sink).ok()),
                Program::Sfnt(d) => ttf_parser::Face::parse(d, 0).ok().and_then(|f| f.outline_glyph(ttf_parser::GlyphId(g as u16), &mut sink)),
                _ => None,
            };
            let b = b.and_then(|_| sink.0.finish()).map(|p| p.bounds());
            match (a, b) {
                (Some(a), Some(b)) => {
                    let close = (a.left() - b.left()).abs() < 1.0 && (a.top() - b.top()).abs() < 1.0 && (a.right() - b.right()).abs() < 1.0 && (a.bottom() - b.bottom()).abs() < 1.0;
                    if close { eq += 1 } else { diff += 1; if diff <= 3 { eprintln!("  gid {g}: ours {a:?} theirs {b:?}"); } }
                }
                (Some(_), None) => ours += 1,
                (None, Some(_)) => theirs += 1,
                (None, None) => {}
            }
        }
        Some((c.num_glyphs(), eq, diff, ours, theirs))
    }

    /// Debug description of a simple-font code.
    pub fn describe_code(&self, code: usize) -> String {
        format!(
            "code {code}: name {:?} gid {} width {} outline {:?}",
            self.code_name.get(code),
            self.gid(code as u32).unwrap_or(0),
            self.widths.get(code).copied().unwrap_or(0.0),
            self.outline(self.gid(code as u32).unwrap_or(0)).map(|p| p.bounds())
        )
    }

    /// Outline of a glyph in glyph space (cached).
    pub fn outline(&self, glyph: GlyphId) -> Option<Arc<Path>> {
        if let Some(p) = self.cache.lock().get(&glyph) {
            return p.clone();
        }
        let p = self.build_outline(glyph).map(Arc::new);
        self.cache.lock().insert(glyph, p.clone());
        p
    }

    /// Glyph id for a glyph name in the CFF charset (for seac composites).
    fn cff_gid_by_name(&self, name: &str) -> Option<u32> {
        match &self.program {
            Program::Cff(d) => {
                let t = ttf_parser::cff::Table::parse(d)?;
                (0..t.number_of_glyphs()).find(|&g| t.glyph_name(ttf_parser::GlyphId(g)) == Some(name)).map(|g| g as u32)
            }
            Program::Sfnt(d) => ttf_parser::Face::parse(d, 0).ok()?.glyph_index_by_name(name).map(|g| g.0 as u32),
            _ => None,
        }
    }

    fn build_outline(&self, glyph: GlyphId) -> Option<Path> {
        if let Some(i) = (glyph >> fallback::FACE_SHIFT).checked_sub(1).filter(|_| self.fallback.is_some()) {
            let face = ttf_parser::Face::parse(fallback::face(i as usize)?, 0).ok()?;
            let mut sink = OutlineSink(PathBuilder::new());
            face.outline_glyph(ttf_parser::GlyphId(glyph as u16), &mut sink)?;
            // Into the units of the main program.
            let k = 1.0 / (face.units_per_em().max(1) as f64 * self.matrix.a);
            return sink.0.finish()?.transform(tiny_skia::Transform::from_scale(k as f32, k as f32));
        }
        if let Some(c) = &self.cff {
            let mut pb = PathBuilder::new();
            let seac = |code: u8| encodings::STANDARD[code as usize].and_then(|n| self.cff_gid_by_name(n));
            c.outline(glyph, &mut pb, &seac)?;
            return pb.finish();
        }
        match &self.program {
            Program::Sfnt(d) => {
                let face = ttf_parser::Face::parse(d, 0).ok()?;
                let mut sink = OutlineSink(PathBuilder::new());
                face.outline_glyph(ttf_parser::GlyphId(glyph as u16), &mut sink)?;
                sink.0.finish()
            }
            Program::Cff(d) => {
                let t = ttf_parser::cff::Table::parse(d)?;
                let mut sink = OutlineSink(PathBuilder::new());
                t.outline(ttf_parser::GlyphId(glyph as u16), &mut sink).ok()?;
                sink.0.finish()
            }
            Program::Type1(t) => {
                // Simple fonts only: `glyph` is the code.
                let name = self.code_name.get(glyph as usize)?.as_deref()?;
                t.outline(name).map(|(p, _)| p)
            }
            Program::None => None,
        }
    }

    pub fn has_program(&self) -> bool {
        !matches!(self.program, Program::None)
    }

    /// For Type 1 programs the "glyph" passed to `outline` is the code.
    pub fn uses_code_as_glyph(&self) -> bool {
        matches!(self.program, Program::Type1(_))
    }
}

/// Glyph lookup for TrueType / OpenType simple fonts.
fn sfnt_glyph(face: &ttf_parser::Face, code: u32, name: Option<&str>, how: &SfntCodes) -> u32 {
    let SfntCodes { symbolic, explicit, is_cff, dingbats } = *how;
    let cmap = face.tables().cmap;
    let lookup = |pid: ttf_parser::PlatformId, eid: u16, c: u32| -> Option<u32> {
        let cm = cmap?;
        for st in cm.subtables {
            if st.platform_id == pid && st.encoding_id == eid {
                if let Some(g) = st.glyph_index(c) {
                    if g.0 != 0 {
                        return Some(g.0 as u32);
                    }
                }
            }
        }
        None
    };
    use ttf_parser::PlatformId::{Macintosh, Unicode, Windows};
    // Name based (CFF flavoured, or explicit non-symbolic encodings).
    if let Some(n) = name {
        if is_cff {
            if let Some(g) = face.glyph_index_by_name(n) {
                return g.0 as u32;
            }
        }
        if dingbats {
            // Named a1 and so on, which only a font for them knows.
            let at = encodings::ZAPF_DINGBATS.iter().position(|z| *z == Some(n)).map_or(code, |p| p as u32);
            if let Some(g) = std14::dingbat(at).and_then(|u| lookup(Windows, 1, u).or_else(|| lookup(Windows, 10, u)).or_else(|| lookup(Unicode, 3, u))) {
                return g;
            }
        }
        if !symbolic || explicit {
            if let Some(u) = glyphlist::name_to_unicode(n) {
                if let Some(g) = lookup(Windows, 1, u).or_else(|| lookup(Windows, 10, u)).or_else(|| lookup(Unicode, 3, u)).or_else(|| lookup(Unicode, 4, u)) {
                    return g;
                }
            }
            if let Some(g) = face.glyph_index_by_name(n) {
                return g.0 as u32;
            }
        }
    }
    // Symbolic lookups.
    if let Some(g) = lookup(Windows, 0, 0xF000 + code).or_else(|| lookup(Windows, 0, code)).or_else(|| lookup(Windows, 0, 0xF100 + code)).or_else(|| lookup(Windows, 0, 0xF200 + code)) {
        return g;
    }
    if let Some(g) = lookup(Macintosh, 0, code) {
        return g;
    }
    if let Some(g) = lookup(Windows, 1, code).or_else(|| lookup(Unicode, 3, code)) {
        return g;
    }
    // Any other table, by code.
    if let Some(g) = cmap.and_then(|c| c.subtables.into_iter().find_map(|t| t.glyph_index(code).filter(|g| g.0 != 0))) {
        return g.0 as u32;
    }
    // No cmap hit: TrueType fonts without a usable cmap map codes to gids.
    if cmap.map(|c| c.subtables.is_empty()).unwrap_or(true) {
        return code;
    }
    0
}

/// CID -> GID for CID-keyed CFF (via the charset). None for name-keyed fonts.
fn cff_cid_map(data: &[u8]) -> Option<HashMap<u16, u16>> {
    let t = ttf_parser::cff::Table::parse(data)?;
    let n = t.number_of_glyphs();
    let mut m = HashMap::with_capacity_and_hasher(n as usize, Default::default());
    let mut any = false;
    for g in 0..n {
        if let Some(cid) = t.glyph_cid(ttf_parser::GlyphId(g)) {
            any = true;
            m.insert(cid, g);
        }
    }
    any.then_some(m)
}

/// Glyph data may be stored in any order, though `loca` then has entries
/// that end before they start. Such a glyph goes on as far as it needs:
/// store each one again, in order.
fn sort_glyphs(d: Vec<u8>) -> Vec<u8> {
    fn sorted(d: &[u8]) -> Option<Vec<u8>> {
        let face = ttf_parser::RawFace::parse(d, 0).ok()?;
        let table = |t: &[u8; 4]| face.table(ttf_parser::Tag::from_bytes(t));
        let (loca, glyf, head) = (table(b"loca")?, table(b"glyf")?, table(b"head")?);
        let long = *head.get(51)? != 0;
        let at: Vec<usize> = if long { loca.as_chunks::<4>().0.iter().map(|b| u32::from_be_bytes(*b) as usize).collect() } else { loca.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b) as usize * 2).collect() };
        if at.windows(2).all(|w| w[0] <= w[1]) {
            return None;
        }
        let mut starts: Vec<usize> = at.clone();
        starts.sort_unstable();
        starts.dedup();
        let (mut body, mut index) = (Vec::with_capacity(glyf.len()), Vec::with_capacity(at.len() * 4));
        for w in at.windows(2) {
            index.extend((body.len() as u32).to_be_bytes());
            let end = if w[1] >= w[0] { w[1] } else { starts[starts.partition_point(|&s| s <= w[0])..].first().copied().unwrap_or(glyf.len()) };
            body.extend_from_slice(glyf.get(w[0]..end.min(glyf.len())).unwrap_or(&[]));
            body.resize(body.len().next_multiple_of(4), 0);
        }
        index.extend((body.len() as u32).to_be_bytes());
        let mut head = head.to_vec();
        head[50..52].copy_from_slice(&[0, 1]);
        let mut out = d.get(..12)?.to_vec();
        let count = face.table_records.len() as usize;
        let mut pos = 12 + count * 16;
        let mut data = Vec::new();
        for r in face.table_records {
            let tag = r.tag.to_bytes();
            let t = match &tag {
                b"glyf" => &body[..],
                b"loca" => &index[..],
                b"head" => &head[..],
                _ => face.table(r.tag).unwrap_or(&[]),
            };
            out.extend(tag);
            for v in [0, pos as u32, t.len() as u32] {
                out.extend(v.to_be_bytes());
            }
            data.extend_from_slice(t);
            data.resize(data.len().next_multiple_of(4), 0);
            pos = 12 + count * 16 + data.len();
        }
        out.extend(data);
        Some(out)
    }
    sorted(&d).unwrap_or(d)
}
