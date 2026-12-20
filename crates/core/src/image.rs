//! Image XObjects and inline images, decoded straight to premultiplied RGBA
//! at (at most) the resolution they will be displayed at. Raw sample streams
//! are box-filtered while they are inflated, so a 6 GB image is never resident.

use crate::color::ColorSpace;
use crate::document::Document;
use crate::filters::{Filter, FilterSpec};
use crate::object::{Dict, Object, Stream};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;

pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, top row first. For stencil masks only alpha matters.
    pub rgba: Vec<u8>,
    pub stencil: bool,
    /// Asks to be smoothed when enlarged.
    pub interpolate: bool,
    /// The part of the image this is: left, top, right, bottom, from 0 to 1.
    pub part: [f64; 4],
}

pub const WHOLE: [f64; 4] = [0.0, 0.0, 1.0, 1.0];

/// Image source: a stream XObject or an inline image.
pub enum ImageSource<'a> {
    Stream(&'a Stream),
    Inline(&'a Dict, &'a [u8]),
}

fn key<'d>(d: &'d Dict, long: &str, short: &str) -> Option<&'d Object> {
    d.get(long).or_else(|| d.get(short))
}

/// Expand inline-image abbreviations of color space names.
fn inline_cs(o: &Object) -> Object {
    match o.as_name() {
        Some(b"G") => Object::name("DeviceGray"),
        Some(b"RGB") => Object::name("DeviceRGB"),
        Some(b"CMYK") => Object::name("DeviceCMYK"),
        Some(b"I") => Object::name("Indexed"),
        _ => match o {
            Object::Array(a) => Object::Array(Arc::new(a.iter().map(inline_cs).collect())),
            _ => o.clone(),
        },
    }
}

struct Params {
    w: usize,
    h: usize,
    bpc: u32,
    cs: Option<ColorSpace>,
    stencil: bool,
    decode: Vec<(f64, f64)>,
    color_key: Option<Vec<(u32, u32)>>,
}

/// Target size: at most `max` per axis (keeps aspect by independent axes).
fn target(w: usize, h: usize, max: Option<(u32, u32)>) -> (usize, usize) {
    // Hard cap to protect memory on absurd images when no hint is given.
    let (mw, mh) = max.map(|(a, b)| (a.max(1) as usize, b.max(1) as usize)).unwrap_or((8192, 8192));
    // Only downsample by a meaningful factor; keep native size otherwise.
    let tw = if w > mw * 3 / 2 { mw } else { w.min(16384) };
    let th = if h > mh * 3 / 2 { mh } else { h.min(16384) };
    (tw.max(1), th.max(1))
}

pub fn decode_image(doc: &Document, src: ImageSource, resources: Option<&Dict>, max: Option<(u32, u32)>) -> Option<DecodedImage> {
    decode_image_cancellable(doc, src, resources, max, None, &|| false)
}

/// As [`decode_image`], but only `part` of the image is needed, if that can
/// be had; `max` is still the size of all of it. `cancel` is polled during long decodes, which then
/// return None (a cancelled decode never yields a partial image).
pub fn decode_image_cancellable(
    doc: &Document,
    src: ImageSource,
    resources: Option<&Dict>,
    mut max: Option<(u32, u32)>,
    mut part: Option<[f64; 4]>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<DecodedImage> {
    let (dict, inline) = match &src {
        ImageSource::Stream(s) => (&s.dict, false),
        ImageSource::Inline(d, _) => (*d, true),
    };
    let r = |o: Option<&Object>| o.map(|x| doc.resolve(x));
    let w = r(key(dict, "Width", "W"))?.as_i64()?.max(0) as usize;
    let h = r(key(dict, "Height", "H"))?.as_i64()?.max(0) as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let stencil = r(key(dict, "ImageMask", "IM")).and_then(|o| o.as_bool()).unwrap_or(false);
    let chain: Vec<FilterSpec> = match &src {
        ImageSource::Stream(s) => doc.filter_chain(&s.dict),
        ImageSource::Inline(d, _) => {
            let mut d2 = Dict::new();
            if let Some(f) = key(d, "Filter", "F") {
                let long = |f: &Object| match f.as_name() {
                    Some(b"AHx") => Object::name("ASCIIHexDecode"),
                    Some(b"A85") => Object::name("ASCII85Decode"),
                    Some(b"LZW") => Object::name("LZWDecode"),
                    Some(b"Fl") => Object::name("FlateDecode"),
                    Some(b"RL") => Object::name("RunLengthDecode"),
                    Some(b"CCF") => Object::name("CCITTFaxDecode"),
                    Some(b"DCT") => Object::name("DCTDecode"),
                    _ => f.clone(),
                };
                let f = match doc.resolve(f) {
                    Object::Array(a) => Object::Array(Arc::new(a.iter().map(long).collect())),
                    f => long(&f),
                };
                d2.insert("Filter", f);
            }
            if let Some(p) = key(d, "DecodeParms", "DP") {
                d2.insert("DecodeParms", p.clone());
            }
            doc.filter_chain(&d2)
        }
    };
    let codec = chain.iter().find(|f| f.filter.is_image_codec()).cloned();
    let mut bpc = if stencil { 1 } else { r(key(dict, "BitsPerComponent", "BPC")).and_then(|o| o.as_i64()).unwrap_or(8) as u32 };
    if let Some(c) = &codec {
        if matches!(c.filter, Filter::Jbig2 | Filter::Ccitt) {
            bpc = 1;
        }
    }
    let cs_obj = r(key(dict, "ColorSpace", "CS"));
    let cs = if stencil {
        None
    } else {
        match cs_obj {
            Some(o) => {
                let o = if inline { inline_cs(&o) } else { o };
                ColorSpace::parse(doc, &o, resources)
            }
            None => None,
        }
    };
    let decode_arr = r(key(dict, "Decode", "D")).and_then(|o| o.f64_array());
    let ncomp_cs = cs.as_ref().map(|c| c.n_comps()).unwrap_or(1);
    let decode = match &decode_arr {
        Some(v) if v.len() >= 2 => v.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect(),
        _ => match &cs {
            Some(c) => c.default_decode(bpc),
            None => vec![(0.0, 1.0)],
        },
    };
    let color_key = match r(dict.get("Mask")) {
        Some(Object::Array(a)) => {
            let v: Vec<u32> = a.iter().filter_map(|o| doc.resolve(o).as_i64()).map(|x| x.max(0) as u32).collect();
            Some(v.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect())
        }
        _ => None,
    };
    let mut p = Params { w, h, bpc, cs, stencil, decode, color_key };

    if part.is_some() {
        // A mask has to be cut at the same places.
        let mask = [dict.get("SMask"), dict.get("Mask")].into_iter().flatten().find_map(|m| doc.resolve(m).as_stream().cloned());
        let same = mask.is_none_or(|m| {
            let size = |k| r(m.dict.get(k)).and_then(|v| v.as_i64());
            let jpx = |c: &[FilterSpec]| c.iter().any(|f| f.filter == Filter::Jpx);
            size("Width") == Some(w as i64) && size("Height") == Some(h as i64) && !jpx(&chain) && !jpx(&doc.filter_chain(&m.dict))
        });
        if !same {
            part = None;
            max = max.map(|(a, b)| (a.min(8192), b.min(8192)));
        }
    }
    let mut cut = WHOLE;

    // Decode the base image.
    let (tw, th) = target(w, h, max);
    let mut img = match codec.as_ref().map(|c| c.filter) {
        Some(Filter::Dct) | Some(Filter::Jpx) | Some(Filter::Jbig2) | Some(Filter::Ccitt) => {
            let codec = codec.clone().unwrap();
            // As it is in the file, if nothing else was done to it.
            let data = match &src {
                ImageSource::Stream(s) if chain[0].filter.is_image_codec() => doc.stream_raw(s),
                _ => read_codec_input(doc, &src, &chain)?.into(),
            };
            // Windows are cut where their mask is, from samples as they are.
            let small = max.filter(|_| part.is_none());
            let strips = Some(&data).filter(|_| codec.filter == Filter::Dct).and_then(|d| crate::jpeg::Jpeg::new(d, small));
            // Given up on in the middle, if one turns out to be broken.
            let broken = AtomicBool::new(false);
            let (cw, ch, comps, mut samples) = match &strips {
                Some(s) => (s.w, s.h, s.comps, Samples::Rows(s, &broken)),
                None => {
                    let (w, h, n, all) = decode_codec(doc, &codec, &data, &p, if codec.filter == Filter::Dct { small } else { max })?;
                    (w, h, n, Samples::All(all))
                }
            };
            p.w = cw;
            p.h = ch;
            if comps != ncomp_cs && !p.stencil {
                // Trust the codec's component count.
                p.cs = Some(match comps {
                    1 => ColorSpace::Gray,
                    4 => ColorSpace::Cmyk,
                    _ => ColorSpace::Rgb,
                });
                p.decode = p.cs.as_ref().unwrap().default_decode(8);
            }
            if let (Filter::Jpx, Some(ColorSpace::Indexed { .. }), None) = (codec.filter, &p.cs, &decode_arr) {
                // Samples were scaled to 8 bits from their own depth.
                let settings = hayro_jpeg2000::DecodeSettings::default();
                if let Ok(i) = hayro_jpeg2000::Image::new(&data, &settings) {
                    p.decode = vec![(0.0, ((1u64 << i.original_bit_depth().min(16)) - 1) as f64)];
                }
            }
            p.bpc = 8;
            let whole = |p: &Params| decode_codec(doc, &codec, &data, p, small).map(|d| Samples::All(d.3));
            if let Some(part) = part {
                let mut win = window(cw, ch, part);
                cut = win.fractions(cw, ch);
                let max = max.map(|m| win.scaled(cw, ch, m));
                let rows = match &samples {
                    Samples::Rows(s, _) => s.many(win.y..win.y + win.h, cancel),
                    Samples::All(_) => None,
                };
                if cancel() {
                    return None;
                }
                let all = match (rows, samples) {
                    (Some(rows), _) => {
                        win.y = 0;
                        rows
                    }
                    (None, Samples::All(all)) => all,
                    (None, _) => decode_codec(doc, &codec, &data, &p, None)?.3,
                };
                let mut all = std::io::Cursor::new(all);
                let mut r = Crop::new(&mut all, &win, cw, comps * 8, cancel);
                (p.w, p.h) = (win.w, win.h);
                let (tw, th) = target(win.w, win.h, max);
                convert_rows(&p, &mut r, tw, th, comps)?
            } else {
                let (tw, th) = target(cw, ch, max);
                let mut made = convert_samples(&p, &samples, tw, th, comps, cancel);
                if broken.load(Relaxed) {
                    samples = whole(&p)?;
                    made = convert_samples(&p, &samples, tw, th, comps, cancel);
                }
                if strips.is_some() && cancel() {
                    return None;
                }
                made?
            }
        }
        _ if part.is_none() && parallel_ok(doc, &src, &chain, tw, th, &p) => {
            let ImageSource::Stream(s) = &src else { unreachable!() };
            let raw = doc.stream_raw(s);
            convert_parallel(&p, &raw, tw, th, if p.stencil { 1 } else { ncomp_cs }, &|part| doc.release(part), cancel)?
        }
        _ => {
            let mut reader: Box<dyn Read + Send + '_> = match &src {
                ImageSource::Stream(s) => doc.stream_reader(s).0,
                ImageSource::Inline(_, data) => {
                    crate::filters::apply_chain(Box::new(*data), &chain).0
                }
            };
            let n = if p.stencil { 1 } else { ncomp_cs };
            if let Some(part) = part {
                let win = window(w, h, part);
                cut = win.fractions(w, h);
                let mut r = Crop::new(&mut reader, &win, w, n * p.bpc as usize, cancel);
                (p.w, p.h) = (win.w, win.h);
                let (tw, th) = target(win.w, win.h, max.map(|m| win.scaled(w, h, m)));
                convert_rows(&p, &mut r, tw, th, n)?
            } else {
                convert_rows(&p, &mut reader, tw, th, n)?
            }
        }
    };
    if part.is_some() && cancel() {
        return None;
    }
    img.part = cut;

    img.interpolate = r(key(dict, "Interpolate", "I")).and_then(|o| o.as_bool()).unwrap_or(false);
    // Soft mask / stencil mask.
    if !p.stencil {
        let (mask, hard) = match r(dict.get("SMask")).filter(|o| o.as_stream().is_some()) {
            Some(m) => (Some(m), false),
            None => (r(dict.get("Mask")), true),
        };
        if let Some(Object::Stream(ms)) = mask {
            // As fine as it will be seen, or as the image if that is finer.
            let room = if part.is_some() { max } else { max.map(|(a, b)| (a.max(img.width), b.max(img.height))) };
            if let Some(m) = decode_image_cancellable(doc, ImageSource::Stream(&ms), resources, room, part, cancel) {
                if m.width > img.width || m.height > img.height {
                    enlarge(&mut img, m.width as usize, m.height as usize);
                }
                apply_alpha(&mut img, &m, hard);
            }
        }
    }
    Some(img)
}

/// A window of an image, in its pixels.
struct Window {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// The pixels needed for `part` of an image, with a few around them to blend
/// with. Starts at a whole byte whatever the bits per pixel.
fn window(w: usize, h: usize, part: [f64; 4]) -> Window {
    let cut = |a: f64, b: f64, n: usize| {
        let from = ((a * n as f64).floor().max(0.0) as usize).min(n - 1).saturating_sub(2) & !7;
        (from, ((b * n as f64).ceil().max(0.0) as usize).saturating_add(3).clamp(from + 1, n) - from)
    };
    let ((x, ww), (y, wh)) = (cut(part[0], part[2], w), cut(part[1], part[3], h));
    Window { x, y, w: ww, h: wh }
}

impl Window {
    fn fractions(&self, w: usize, h: usize) -> [f64; 4] {
        let (w, h) = (w as f64, h as f64);
        [self.x as f64 / w, self.y as f64 / h, (self.x + self.w) as f64 / w, (self.y + self.h) as f64 / h]
    }
    /// Size it has when all of the image has size `max`.
    fn scaled(&self, w: usize, h: usize, max: (u32, u32)) -> (u32, u32) {
        let f = |part: usize, n: usize, max: u32| (part as f64 / n as f64 * max as f64).ceil().max(1.0) as u32;
        (f(self.w, w, max.0), f(self.h, h, max.1))
    }
}

/// The rows of a window of an image, out of all of its data.
struct Crop<'a> {
    from: &'a mut dyn Read,
    cancel: &'a (dyn Fn() -> bool + Sync),
    /// Bytes to drop before the first row.
    before: usize,
    row: Vec<u8>,
    /// What of each row is kept, and how much of that has been given out.
    keep: std::ops::Range<usize>,
    given: usize,
    left: usize,
}

impl<'a> Crop<'a> {
    fn new(from: &'a mut dyn Read, win: &Window, w: usize, bits: usize, cancel: &'a (dyn Fn() -> bool + Sync)) -> Crop<'a> {
        let row = (w * bits).div_ceil(8);
        let keep = win.x * bits / 8..((win.x + win.w) * bits).div_ceil(8);
        Crop { from, cancel, before: row * win.y, row: vec![0; row], given: keep.len(), keep, left: win.h }
    }
}

impl Read for Crop<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.before > 0 {
            let mut junk = vec![0u8; self.before.min(1 << 20)];
            while self.before > 0 {
                let n = self.before.min(junk.len());
                match if (self.cancel)() { 0 } else { self.from.read(&mut junk[..n])? } {
                    0 => return Ok(0),
                    n => self.before -= n,
                }
            }
        }
        if self.given == self.keep.len() {
            if self.left == 0 || (self.cancel)() {
                return Ok(0);
            }
            let mut got = 0;
            while got < self.row.len() {
                match self.from.read(&mut self.row[got..])? {
                    0 => break,
                    n => got += n,
                }
            }
            if got == 0 {
                return Ok(0);
            }
            self.row[got..].fill(0);
            self.left -= 1;
            self.given = 0;
        }
        let src = &self.row[self.keep.clone()][self.given..];
        let n = src.len().min(out.len());
        out[..n].copy_from_slice(&src[..n]);
        self.given += n;
        Ok(n)
    }
}

/// A single plain Flate filter on a large, downsampled stream image.
fn parallel_ok(_doc: &Document, src: &ImageSource, chain: &[FilterSpec], tw: usize, th: usize, p: &Params) -> bool {
    let ImageSource::Stream(s) = src else { return false };
    let big = match &s.data {
        crate::object::StreamData::File { len, .. } => *len >= 4 << 20,
        crate::object::StreamData::Owned(v) => v.len() >= 4 << 20,
    };
    big && (tw != p.w || th != p.h)
        && chain.len() == 1
        && chain[0].filter == Filter::Flate
        && chain[0].params.as_ref().and_then(|d| d.get("Predictor")).and_then(|o| o.as_i64()).unwrap_or(1) <= 1
}

fn read_codec_input(doc: &Document, src: &ImageSource, chain: &[FilterSpec]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match src {
        ImageSource::Stream(s) => {
            let (mut r, _) = doc.stream_reader(s);
            r.read_to_end(&mut out).ok()?;
        }
        ImageSource::Inline(_, data) => {
            let (mut r, _) = crate::filters::apply_chain(Box::new(*data), chain);
            r.read_to_end(&mut out).ok()?;
        }
    }
    Some(out)
}

/// Returns (w, h, components, 8-bit interleaved samples).
fn decode_codec(doc: &Document, codec: &FilterSpec, data: &[u8], p: &Params, max: Option<(u32, u32)>) -> Option<(usize, usize, usize, Vec<u8>)> {
    match codec.filter {
        Filter::Dct => {
            let way = crate::jpeg::way(data, max)?;
            let (w, h, px) = crate::jpeg::decode(data, way)?;
            Some((w, h, way.comps, px))
        }
        Filter::Jpx => {
            // A palette in the PDF is for the indices as they are.
            let indexed = matches!(p.cs, Some(ColorSpace::Indexed { .. }));
            // Only as many of its resolutions as will be seen.
            let target_resolution = max.filter(|_| !indexed);
            let settings = hayro_jpeg2000::DecodeSettings { resolve_palette_indices: !indexed, target_resolution, ..Default::default() };
            let img = hayro_jpeg2000::Image::new(data, &settings).ok()?;
            let (w, h) = (img.width() as usize, img.height() as usize);
            let alpha = img.has_alpha();
            let nc = img.color_space().num_channels() as usize;
            let mut ctx = hayro_jpeg2000::DecoderContext::default();
            let dec = img.decode(&mut ctx).ok()?;
            let raw = dec.data_u8().ok()?;
            let total = nc + alpha as usize;
            // Drop alpha (SMaskInData is rare; treat as opaque).
            let px: Vec<u8> = if alpha {
                raw.chunks(total).flat_map(|c| c[..nc].to_vec()).collect()
            } else {
                raw
            };
            let comps = if nc == 0 { 1 } else { nc };
            Some((w, h, comps, px))
        }
        Filter::Jbig2 => {
            let settings = hayro_jbig2::DecodeSettings::default();
            let globals_data = codec
                .params
                .as_ref()
                .and_then(|d| d.get("JBIG2Globals"))
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_stream().and_then(|s| doc.decode_stream(s).ok()));
            let globals = globals_data.as_ref().and_then(|g| hayro_jbig2::Globals::new(g, &settings).ok());
            let page = hayro_jbig2::Page::new_embedded(data, globals.as_ref(), &settings).ok()?;
            let bm = page.decode().ok()?;
            let px = bm.data_u8().ok()?; // 0 = black, 255 = white
            // Express as 8-bit gray, then the 1-bit decode array semantics below
            // are handled by treating it as /DeviceGray samples.
            Some((bm.width() as usize, bm.height() as usize, 1, px))
        }
        Filter::Ccitt => {
            let params = codec.params.clone().unwrap_or_default();
            let gi = |k: &str, d: i64| params.get(k).and_then(|o| o.as_i64()).unwrap_or(d);
            let gb = |k: &str| params.get(k).and_then(|o| o.as_bool()).unwrap_or(false);
            let k = gi("K", 0);
            let columns = gi("Columns", 1728).max(1) as u32;
            let rows = gi("Rows", p.h as i64).max(0) as u32;
            let settings = hayro_ccitt::DecodeSettings {
                columns,
                rows,
                end_of_block: params.get("EndOfBlock").and_then(|o| o.as_bool()).unwrap_or(true),
                end_of_line: gb("EndOfLine"),
                rows_are_byte_aligned: gb("EncodedByteAlign"),
                encoding: if k < 0 {
                    hayro_ccitt::EncodingMode::Group4
                } else if k == 0 {
                    hayro_ccitt::EncodingMode::Group3_1D
                } else {
                    hayro_ccitt::EncodingMode::Group3_2D
                },
                strict: false,
                cancel: None,
            };
            struct Sink {
                w: u32,
                rows: Vec<u8>,
            }
            impl hayro_ccitt::Decoder for Sink {
                fn push_row(&mut self, changes: &[u32]) {
                    let mut white = true;
                    let mut x = 0u32;
                    let mut row = vec![255u8; self.w as usize];
                    for &c in changes.iter().chain(std::iter::once(&self.w)) {
                        let c = c.min(self.w);
                        if !white {
                            for v in &mut row[x as usize..c as usize] {
                                *v = 0;
                            }
                        }
                        x = c;
                        white = !white;
                    }
                    self.rows.extend_from_slice(&row);
                }
            }
            let mut sink = Sink { w: columns, rows: Vec::new() };
            let _ = hayro_ccitt::decode(data, &mut sink, &settings);
            let mut px = sink.rows;
            let h = px.len() / columns as usize;
            if gb("BlackIs1") {
                for v in px.iter_mut() {
                    *v = 255 - *v;
                }
            }
            Some((columns as usize, h, 1, px))
        }
        _ => None,
    }
}

/// Read raw sample rows from `r`, convert to RGBA and box-downsample to (tw, th).
/// Converts raw sample rows of an image to RGBA (straight alpha).
struct RowConv<'p> {
    p: &'p Params,
    w: usize,
    bpc: usize,
    ncomp: usize,
    row_bytes: usize,
    single_lut: Option<Vec<[u8; 4]>>,
    cs: ColorSpace,
    fast_rgb: bool,
    /// Plain CMYK, or all of it inverted.
    fast_cmyk: Option<bool>,
    /// Table of sRGB over the raw sample values, for colors slow to convert.
    grid: Option<(Vec<usize>, Vec<f32>)>,
    /// Every converted pixel is opaque.
    opaque: bool,
}

impl<'p> RowConv<'p> {
    fn new(p: &'p Params, ncomp: usize) -> Self {
        let bpc = p.bpc.clamp(1, 16) as usize;
        let row_bytes = (p.w * ncomp * bpc).div_ceil(8);
        let lut_size = 1usize << bpc.min(8);
        let single_lut: Option<Vec<[u8; 4]>> = (ncomp == 1).then(|| {
            let mut t = vec![[0u8; 4]; lut_size];
            for (raw, e) in t.iter_mut().enumerate() {
                let v = Self::decode_val(p, bpc, 0, raw as u32);
                if p.stencil {
                    // 0 = paint (alpha 255) unless Decode is [1 0].
                    *e = [0, 0, 0, if v < 0.5 { 255 } else { 0 }];
                } else {
                    let cs = p.cs.as_ref().unwrap_or(&ColorSpace::Gray);
                    let rgb = cs.to_rgb(&[v]);
                    *e = [(rgb[0] * 255.0 + 0.5) as u8, (rgb[1] * 255.0 + 0.5) as u8, (rgb[2] * 255.0 + 0.5) as u8, 255];
                }
            }
            t
        });
        let cs = p.cs.clone().unwrap_or(ColorSpace::Gray);
        let identity_decode = p.decode.iter().all(|&(a, b)| a == 0.0 && b == 1.0);
        let fast_rgb = bpc == 8 && matches!(cs, ColorSpace::Rgb) && identity_decode;
        let inverted = p.decode.len() >= 4 && p.decode.iter().all(|&(a, b)| a == 1.0 && b == 0.0);
        let fast_cmyk = (bpc == 8 && ncomp == 4 && matches!(cs, ColorSpace::Cmyk) && (identity_decode || inverted)).then_some(inverted);
        let side = if ncomp == 3 { 33 } else { 17 };
        let cells = (side as usize).pow(ncomp.min(4) as u32);
        let slow = !fast_rgb && fast_cmyk.is_none() && !(matches!(cs, ColorSpace::Rgb) && bpc == 8);
        let grid = (slow && matches!(ncomp, 3 | 4) && cs.n_comps() == ncomp && p.w * p.h > cells * 2).then(|| {
            use rayon::prelude::*;
            let mut t = vec![0f32; cells * 3];
            t.par_chunks_mut(3 * side).enumerate().for_each(|(i, row)| {
                for (j, o) in row.chunks_exact_mut(3).enumerate() {
                    let mut k = i * side + j;
                    let mut c = [0f64; 4];
                    for n in (0..ncomp).rev() {
                        let (d0, d1) = p.decode.get(n).copied().unwrap_or((0.0, 1.0));
                        c[n] = d0 + (k % side) as f64 / (side - 1) as f64 * (d1 - d0);
                        k /= side;
                    }
                    let rgb = cs.to_rgb(&c[..ncomp]);
                    (o[0], o[1], o[2]) = (rgb[0] as f32, rgb[1] as f32, rgb[2] as f32);
                }
            });
            (vec![side; ncomp], t)
        });
        let opaque = p.color_key.is_none() && !p.stencil;
        RowConv { p, w: p.w, bpc, ncomp, row_bytes, single_lut, cs, fast_rgb, fast_cmyk, grid, opaque }
    }

    fn decode_val(p: &Params, bpc: usize, c: usize, raw: u32) -> f64 {
        let maxv = ((1u32 << bpc) - 1) as f64;
        let (d0, d1) = p.decode.get(c).copied().unwrap_or((0.0, 1.0));
        let v = if bpc > 8 { raw as f64 / 255.0 * maxv } else { raw as f64 };
        d0 + v * (d1 - d0) / maxv
    }

    fn raw_at(&self, row: &[u8], idx: usize) -> u32 {
        match self.bpc {
            8 => row[idx] as u32,
            16 => row[idx * 2] as u32,
            bpc => {
                let bit = idx * bpc;
                let mut v = 0u32;
                for k in 0..bpc {
                    let b = bit + k;
                    v = v << 1 | ((row[b / 8] >> (7 - b % 8)) & 1) as u32;
                }
                v
            }
        }
    }

    fn convert(&self, row: &[u8], rgba_row: &mut [u8]) {
        let (w, bpc, ncomp) = (self.w, self.bpc, self.ncomp);
        if self.fast_rgb {
            for (d, s) in rgba_row.chunks_exact_mut(4).zip(row.chunks_exact(3)).take(w) {
                d[..3].copy_from_slice(s);
                d[3] = 255;
            }
        } else if let Some(inv) = self.fast_cmyk {
            let flip = if inv { 255 } else { 0 };
            crate::color::cmyk_row(&row.as_chunks().0[..w], flip, &mut rgba_row.as_chunks_mut().0[..w]);
        } else if let Some((sides, table)) = &self.grid {
            let k = 1.0 / ((1u32 << bpc.min(8)) - 1) as f64;
            let mut last = ([0u32; 4], [0u8; 4]);
            for (x, d) in rgba_row.chunks_exact_mut(4).enumerate().take(w) {
                let mut raw = [0u32; 4];
                for c in 0..ncomp {
                    raw[c] = self.raw_at(row, x * ncomp + c);
                }
                if x == 0 || raw != last.0 {
                    let o = crate::icc::simplex(sides, table, &raw.map(|v| v as f64 * k));
                    last = (raw, [(o[0] * 255.0 + 0.5) as u8, (o[1] * 255.0 + 0.5) as u8, (o[2] * 255.0 + 0.5) as u8, 255]);
                }
                d.copy_from_slice(&last.1);
            }
        } else if let Some(lut) = &self.single_lut {
            if bpc == 8 {
                for x in 0..w {
                    rgba_row[x * 4..x * 4 + 4].copy_from_slice(&lut[row[x] as usize]);
                }
            } else if bpc < 8 {
                let per = 8 / bpc;
                let mask = (1u8 << bpc) - 1;
                for x in 0..w {
                    let b = row[x / per];
                    let shift = 8 - bpc * (x % per + 1);
                    rgba_row[x * 4..x * 4 + 4].copy_from_slice(&lut[((b >> shift) & mask) as usize]);
                }
            } else {
                for x in 0..w {
                    rgba_row[x * 4..x * 4 + 4].copy_from_slice(&lut[row[x * 2] as usize]);
                }
            }
        } else {
            let mut comps = [0f64; 32];
            for x in 0..w {
                for c in 0..ncomp.min(32) {
                    comps[c] = Self::decode_val(self.p, bpc, c, self.raw_at(row, x * ncomp + c));
                }
                let rgb = self.cs.to_rgb(&comps[..ncomp.min(32)]);
                let o = x * 4;
                rgba_row[o] = (rgb[0] * 255.0 + 0.5) as u8;
                rgba_row[o + 1] = (rgb[1] * 255.0 + 0.5) as u8;
                rgba_row[o + 2] = (rgb[2] * 255.0 + 0.5) as u8;
                rgba_row[o + 3] = 255;
            }
        }
        if let Some(ck) = &self.p.color_key {
            for x in 0..w {
                let ok = ck.len() >= ncomp
                    && (0..ncomp).all(|c| {
                        let raw = self.raw_at(row, x * ncomp + c);
                        raw >= ck[c].0 && raw <= ck[c].1
                    });
                if ok {
                    rgba_row[x * 4..x * 4 + 4].fill(0);
                }
            }
        }
    }
}

/// Averages source pixels over those of the output. Rows are added up as they
/// come, and only once per output row along it.
struct Shrink<'a> {
    conv: &'a RowConv<'a>,
    /// Where each output pixel begins.
    spans: &'a [usize],
    /// Plain RGB is added up as it is.
    raw: bool,
    rgba: Vec<u8>,
    sums: Vec<u16>,
    rows: u32,
}

/// Output pixel j of tw begins at ceil(j * w / tw): pixel x goes to
/// floor(x * tw / w).
fn spans(w: usize, tw: usize) -> Vec<usize> {
    (0..=tw).map(|x| (x * w).div_ceil(tw)).collect()
}

impl<'a> Shrink<'a> {
    fn new(conv: &'a RowConv<'a>, spans: &'a [usize]) -> Shrink<'a> {
        let raw = conv.fast_rgb && conv.opaque && conv.ncomp == 3;
        let rgba = if raw { Vec::new() } else { vec![0; conv.w * 4] };
        Shrink { conv, spans, raw, rgba, sums: vec![0; conv.w * if raw { 3 } else { 4 }], rows: 0 }
    }

    /// Another row for the output row of `acc`.
    fn add(&mut self, row: &[u8], acc: &mut [u32]) {
        if self.rows == 257 {
            self.settle(acc);
        }
        self.rows += 1;
        let src = if self.raw {
            row
        } else {
            self.conv.convert(row, &mut self.rgba);
            if !self.conv.opaque {
                for p in self.rgba.as_chunks_mut::<4>().0 {
                    let a = p[3] as u32;
                    (0..3).for_each(|c| p[c] = (p[c] as u32 * a / 255) as u8);
                }
            }
            &self.rgba
        };
        for (s, &v) in self.sums.iter_mut().zip(src) {
            *s += v as u16;
        }
    }

    /// Before going on to another output row: add all to `acc`, 5 values for
    /// each pixel: premultiplied r, g, b, alpha, and how many there were.
    fn settle(&mut self, acc: &mut [u32]) {
        if self.rows == 0 {
            return;
        }
        for (a, span) in acc.as_chunks_mut::<5>().0.iter_mut().zip(self.spans.windows(2)) {
            let n = (span[1] - span[0]) as u32 * self.rows;
            let mut t = [0u32; 4];
            if self.raw {
                for p in self.sums[span[0] * 3..span[1] * 3].as_chunks::<3>().0 {
                    (0..3).for_each(|c| t[c] += p[c] as u32);
                }
                t[3] = n * 255;
            } else {
                for p in self.sums[span[0] * 4..span[1] * 4].as_chunks::<4>().0 {
                    (0..4).for_each(|c| t[c] += p[c] as u32);
                }
            }
            (0..4).for_each(|c| a[c] += t[c]);
            a[4] += n;
        }
        self.sums.fill(0);
        self.rows = 0;
    }
}

fn flush_row(acc: &[u32], out: &mut [u8]) {
    for (o, a) in out.chunks_exact_mut(4).zip(acc.chunks_exact(5)) {
        let n = a[4].max(1);
        o[0] = (a[0] / n) as u8;
        o[1] = (a[1] / n) as u8;
        o[2] = (a[2] / n) as u8;
        o[3] = (a[3] / n) as u8;
    }
}

fn convert_rows(p: &Params, r: &mut dyn Read, tw: usize, th: usize, ncomp: usize) -> Option<DecodedImage> {
    let (w, h) = (p.w, p.h);
    let conv = RowConv::new(p, ncomp);
    let row_bytes = conv.row_bytes;
    let spans = spans(w, tw);
    let mut row = vec![0u8; row_bytes];
    let downsample = tw != w || th != h;
    let mut acc: Vec<u32> = if downsample { vec![0; tw * 5] } else { Vec::new() };
    let mut sum = downsample.then(|| Shrink::new(&conv, &spans));
    let mut out = vec![0u8; tw * th * 4];
    let mut cur_out_y = 0usize;
    for y in 0..h {
        // Read one row (short reads at EOF leave zeros).
        let mut got = 0;
        while got < row_bytes {
            match r.read(&mut row[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(_) => break,
            }
        }
        if got == 0 {
            // Truncated image: keep what we have.
            if y == 0 {
                return None;
            }
            break;
        }
        row[got..].fill(0);
        let Some(sum) = &mut sum else {
            conv.convert(&row, &mut out[y * w * 4..(y + 1) * w * 4]);
            continue;
        };
        let oy = (y * th) / h;
        if oy != cur_out_y {
            sum.settle(&mut acc);
            flush_row(&acc, &mut out[cur_out_y * tw * 4..(cur_out_y + 1) * tw * 4]);
            acc.fill(0);
            cur_out_y = oy;
        }
        sum.add(&row, &mut acc);
    }
    if let Some(sum) = &mut sum {
        sum.settle(&mut acc);
        flush_row(&acc, &mut out[cur_out_y * tw * 4..(cur_out_y + 1) * tw * 4]);
    } else {
        premultiply(&mut out, conv.opaque);
    }
    Some(DecodedImage { width: tw as u32, height: th as u32, rgba: out, stencil: p.stencil, interpolate: false, part: WHOLE })
}

fn premultiply(px: &mut [u8], opaque: bool) {
    if opaque {
        return;
    }
    for px in px.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        (0..3).for_each(|c| px[c] = (px[c] as u32 * a / 255) as u8);
    }
}

/// What a codec gave: all of it, or what it can be asked for in parts, and
/// whether one of those could not be read.
enum Samples<'a> {
    All(Vec<u8>),
    Rows(&'a crate::jpeg::Jpeg<'a>, &'a AtomicBool),
}

/// The same for samples that are all there, or can be had in parts: on
/// several cores.
fn convert_samples(p: &Params, from: &Samples, tw: usize, th: usize, ncomp: usize, cancel: &(dyn Fn() -> bool + Sync)) -> Option<DecodedImage> {
    use rayon::prelude::*;
    let (w, h) = (p.w, p.h);
    let conv = RowConv::new(p, ncomp);
    let rb = conv.row_bytes;
    if rb == 0 || matches!(from, Samples::All(d) if d.is_empty()) {
        return None;
    }
    let spans = spans(w, tw);
    let mut out = vec![0u8; tw * th * 4];
    // Output rows for one core at a time.
    let rows = match from {
        Samples::All(_) => 300_000 * th / (w * h),
        Samples::Rows(j, _) => (j.grain() * th).div_ceil(h),
    };
    let rows = rows.clamp(1, th);
    let first_of = |oy: usize| (oy * h).div_ceil(th);
    let same = tw == w && th == h;
    let band = |b: usize, out: &mut [u8]| {
        let (first, n) = (b * rows, out.len() / (tw * 4));
        let mut sum = (!same).then(|| (Shrink::new(&conv, &spans), vec![0u32; tw * 5]));
        let mut oy = first;
        let mut put = |y: usize, row: &[u8]| {
            let line = &mut out[(oy - first) * tw * 4..][..tw * 4];
            if let Some((sum, acc)) = &mut sum {
                sum.add(row, acc);
                if y + 1 < first_of(oy + 1) {
                    return;
                }
                sum.settle(acc);
                flush_row(acc, line);
                acc.fill(0);
            } else {
                conv.convert(row, line);
            }
            oy += 1;
        };
        let want = first_of(first)..first_of(first + n);
        match from {
            Samples::All(d) => {
                let mut short = Vec::new();
                for y in want {
                    let Some(row) = row_of(d, y, rb, &mut short) else { break };
                    put(y, row);
                }
            }
            Samples::Rows(j, broken) => {
                if broken.load(Relaxed) || cancel() {
                    return;
                }
                if j.each(want, &mut put).is_none() {
                    return broken.store(true, Relaxed);
                }
            }
        }
        match &mut sum {
            // What there is of a row, if the data ended in it.
            Some((sum, acc)) if oy < first + n => {
                sum.settle(acc);
                flush_row(acc, &mut out[(oy - first) * tw * 4..][..tw * 4]);
            }
            Some(_) => {}
            None => premultiply(out, conv.opaque),
        }
    };
    match from {
        _ if rows == th => band(0, &mut out),
        Samples::All(_) => out.par_chunks_mut(rows * tw * 4).enumerate().for_each(|(b, out)| band(b, out)),
        Samples::Rows(..) => _ = crate::jpeg::in_order(out.chunks_mut(rows * tw * 4), |b, out| Some(band(b, out))),
    }
    Some(DecodedImage { width: tw as u32, height: th as u32, rgba: out, stencil: p.stencil, interpolate: false, part: WHOLE })
}

/// Row `y` of `rb` bytes, with zeros for what is missing at the end.
fn row_of<'a>(data: &'a [u8], y: usize, rb: usize, short: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    let all = data.get(y * rb..).filter(|d| !d.is_empty())?;
    if let Some(r) = all.get(..rb) {
        return Some(r);
    }
    short.clear();
    short.extend_from_slice(all);
    short.resize(rb, 0);
    Some(short)
}

/// Huge Flate images being downsampled: inflate in parallel and box-filter
/// each piece of output on the worker that produced it.
fn convert_parallel(
    p: &Params,
    data: &[u8],
    tw: usize,
    th: usize,
    ncomp: usize,
    release: &(dyn Fn(&[u8]) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<DecodedImage> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    let (w, h) = (p.w, p.h);
    let conv = RowConv::new(p, ncomp);
    let spans = spans(w, tw);
    let rb = conv.row_bytes;
    if rb == 0 {
        return None;
    }
    let acc = Mutex::new(vec![0u32; tw * th * 5]);
    // Rows split across pieces: assembled here.
    let partial: Mutex<HashMap<usize, (Vec<u8>, usize)>> = Mutex::new(HashMap::new());
    let total_rows_bytes = (rb * h) as u64;
    let process = |rows: &mut dyn Iterator<Item = (usize, &[u8])>| {
        let mut sum = Shrink::new(&conv, &spans);
        let mut last = usize::MAX;
        let mut local: Vec<u32> = Vec::new();
        let mut lo = usize::MAX;
        let flush_local = |local: &mut Vec<u32>, lo: usize| {
            if lo != usize::MAX {
                let mut g = acc.lock().unwrap();
                for (d, s) in g[lo * tw * 5..lo * tw * 5 + local.len()].iter_mut().zip(local.iter()) {
                    *d += *s;
                }
            }
            local.clear();
        };
        for (y, row) in rows {
            let oy = (y * th) / h;
            if oy != last && last != usize::MAX {
                let k = (last - lo) * tw * 5;
                sum.settle(&mut local[k..k + tw * 5]);
            }
            last = oy;
            if lo == usize::MAX || oy < lo || oy >= lo + local.len() / (tw * 5) {
                // New output-row window.
                if oy != lo + local.len() / (tw * 5).max(1) || lo == usize::MAX {
                    flush_local(&mut local, lo);
                    lo = oy;
                }
                local.resize(local.len() + tw * 5, 0);
            }
            let k = (oy - lo) * tw * 5;
            sum.add(row, &mut local[k..k + tw * 5]);
        }
        if last != usize::MAX {
            let k = (last - lo) * tw * 5;
            sum.settle(&mut local[k..k + tw * 5]);
        }
        flush_local(&mut local, lo);
    };
    let sink = |off: u64, bytes: &[u8]| {
        if off >= total_rows_bytes {
            return;
        }
        let bytes = &bytes[..bytes.len().min((total_rows_bytes - off) as usize)];
        let off = off as usize;
        let end = off + bytes.len();
        let first_full = off.div_ceil(rb);
        let last_full = end / rb; // exclusive
        // Fragments at both ends.
        let frag = |y: usize, from: usize, to: usize| {
            let piece = &bytes[from - off..to - off];
            let mut g = partial.lock().unwrap();
            let e = g.entry(y).or_insert_with(|| (vec![0u8; rb], 0));
            e.0[from - y * rb..to - y * rb].copy_from_slice(piece);
            e.1 += piece.len();
            if e.1 == rb {
                let (row, _) = g.remove(&y).unwrap();
                drop(g);
                process(&mut std::iter::once((y, &row[..])));
            }
        };
        if first_full > last_full {
            // Entirely inside one row.
            frag(off / rb, off, end);
            return;
        }
        if off % rb != 0 {
            frag(off / rb, off, first_full * rb);
        }
        if end % rb != 0 && last_full < h {
            frag(last_full, last_full * rb, end);
        }
        let mut it = (first_full..last_full).map(|y| (y, &bytes[y * rb - off..(y + 1) * rb - off]));
        process(&mut it);
    };
    let chunk = std::env::var("CORPETI_INFLATE_CHUNK").ok().and_then(|v| v.parse().ok()).unwrap_or(512usize << 10);
    crate::inflate::inflate_parallel_each(data, chunk, &sink, release, cancel);
    if cancel() {
        return None;
    }
    // Truncated streams: incomplete rows still count with what arrived.
    for (y, (row, _)) in partial.into_inner().unwrap() {
        process(&mut std::iter::once((y, &row[..])));
    }
    let acc = acc.into_inner().unwrap();
    let mut out = vec![0u8; tw * th * 4];
    for oy in 0..th {
        flush_row(&acc[oy * tw * 5..(oy + 1) * tw * 5], &mut out[oy * tw * 4..(oy + 1) * tw * 4]);
    }
    Some(DecodedImage { width: tw as u32, height: th as u32, rgba: out, stencil: p.stencil, interpolate: false, part: WHOLE })
}

/// Give `img` at least w x h samples, so that a finer mask keeps its detail.
fn enlarge(img: &mut DecodedImage, w: usize, h: usize) {
    let (iw, ih) = (img.width as usize, img.height as usize);
    let (w, h) = (w.max(iw), h.max(ih));
    let smooth = img.interpolate || w < iw * 4 || h < ih * 4;
    // Nearest samples and the weight (of 256) of the second.
    let axis = |n: usize, from: usize| -> Vec<(usize, usize, u32)> {
        (0..n)
            .map(|i| {
                if !smooth {
                    let k = i * from / n;
                    return (k, k, 0);
                }
                let p = ((i as f64 + 0.5) * from as f64 / n as f64 - 0.5).clamp(0.0, (from - 1) as f64);
                (p as usize, (p as usize + 1).min(from - 1), (p.fract() * 256.0) as u32)
            })
            .collect()
    };
    let (ax, ay) = (axis(w, iw), axis(h, ih));
    let src = img.rgba.as_chunks::<4>().0;
    let mut out = Vec::with_capacity(w * h * 4);
    for &(y0, y1, fy) in &ay {
        for &(x0, x1, fx) in &ax {
            let (a, b, c, d) = (src[y0 * iw + x0], src[y0 * iw + x1], src[y1 * iw + x0], src[y1 * iw + x1]);
            out.extend((0..4).map(|k| {
                let top = a[k] as u32 * (256 - fx) + b[k] as u32 * fx;
                let bot = c[k] as u32 * (256 - fx) + d[k] as u32 * fx;
                ((top * (256 - fy) + bot * fy + 32768) >> 16) as u8
            }));
        }
    }
    (img.width, img.height, img.rgba) = (w as u32, h as u32, out);
}

/// Multiply `img` alpha by the luminance (or stencil alpha) of `mask`, resampled.
fn apply_alpha(img: &mut DecodedImage, mask: &DecodedImage, stencil: bool) {
    let (w, h) = (img.width as usize, img.height as usize);
    let (mw, mh) = (mask.width as usize, mask.height as usize);
    for y in 0..h {
        let my = (y * mh / h).min(mh - 1);
        for x in 0..w {
            let mx = (x * mw / w).min(mw - 1);
            let m = &mask.rgba[(my * mw + mx) * 4..(my * mw + mx) * 4 + 4];
            let a = if stencil || mask.stencil {
                // Stencil mask: its alpha is 255 where the image is painted.
                m[3] as u32
            } else {
                m[0] as u32 // gray: r = g = b
            };
            let p = &mut img.rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
            for c in p.iter_mut() {
                *c = (*c as u32 * a / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_window_of_an_image_matches_the_whole() {
        // 1, 4 and 8 bits, with a mask of the same size and without.
        for (bits, cs, mask) in [(1, "/DeviceGray", false), (4, "/DeviceRGB", false), (8, "/DeviceCMYK", false), (8, "/DeviceRGB", true)] {
            let (w, h) = (101usize, 67usize);
            let n = match cs { "/DeviceGray" => 1, "/DeviceRGB" => 3, _ => 4 };
            let mut v = 7u32;
            let mut noise = |len: usize| (0..len).map(|_| { v = v.wrapping_mul(1664525).wrapping_add(1013904223); (v >> 24) as u8 }).collect::<Vec<u8>>();
            let (data, alpha) = (noise((w * n * bits).div_ceil(8) * h), noise(w * h));
            let m = if mask { "/SMask 2 0 R" } else { "" };
            let mut f = format!("%PDF-1.7\n1 0 obj << /Width {w} /Height {h} /BitsPerComponent {bits} /ColorSpace {cs} {m} /Length {} >> stream\n", data.len()).into_bytes();
            f.extend(&data);
            f.extend(format!("\nendstream endobj\n2 0 obj << /Width {w} /Height {h} /BitsPerComponent 8 /ColorSpace /DeviceGray /Length {} >> stream\n", alpha.len()).bytes());
            f.extend(&alpha);
            f.extend(b"\nendstream endobj\n3 0 obj << /Type /Catalog /Pages 4 0 R >> endobj\n4 0 obj << /Type /Pages /Count 0 /Kids [] >> endobj\ntrailer << /Root 3 0 R >>");
            let doc = Document::from_bytes(f).unwrap();
            let Object::Stream(s) = doc.get(crate::ObjRef::new(1, 0)) else { panic!() };
            let get = |part| decode_image_cancellable(&doc, ImageSource::Stream(&s), None, Some((1000, 1000)), part, &|| false).unwrap();
            let all = get(None);
            assert_eq!((all.width, all.height, all.part), (101, 67, WHOLE));
            for part in [[0.3, 0.4, 0.5, 0.6], [0.0, 0.0, 0.1, 0.1], [0.95, 0.9, 1.0, 1.0]] {
                let win = get(Some(part));
                let (x, y) = ((win.part[0] * w as f64).round() as usize, (win.part[1] * h as f64).round() as usize);
                assert!(win.part[0] <= part[0] && win.part[3] >= part[3] && (win.width as usize) < w);
                for r in 0..win.height as usize {
                    let (a, b, n) = (r * win.width as usize * 4, ((y + r) * w + x) * 4, win.width as usize * 4);
                    assert!(win.rgba[a..a + n] == all.rgba[b..b + n], "{bits} {cs} row {r}");
                }
            }
        }
    }

    /// JPEGs read in strips: windows are cut from the same picture as before,
    /// broken ones are read as a whole, and giving up leaves nothing half done.
    #[test]
    fn strips_of_jpegs() {
        let files: [(&[u8], &str); 3] = [
            (include_bytes!("../tests/data/rst_420.jpg"), "/DeviceRGB"),
            (include_bytes!("../tests/data/rst_cmyk.jpg"), "/DeviceCMYK"),
            (include_bytes!("../tests/data/rst_gray.jpg"), "/DeviceGray"),
        ];
        for (jpg, cs) in files {
            let colors = crate::jpeg::way(jpg, None).unwrap();
            let (w, h, samples) = crate::jpeg::decode(jpg, colors).unwrap();
            let make = |jpg: &[u8]| {
                let mut f = format!("%PDF-1.7\n1 0 obj << /Width {w} /Height {h} /BitsPerComponent 8 /ColorSpace {cs} /Filter /DCTDecode /Length {} >> stream\n", jpg.len()).into_bytes();
                f.extend(jpg);
                f.extend(b"\nendstream endobj\n3 0 obj << /Type /Catalog /Pages 4 0 R >> endobj\n4 0 obj << /Type /Pages /Count 0 /Kids [] >> endobj\ntrailer << /Root 3 0 R >>");
                let doc = Document::from_bytes(f).unwrap();
                let Object::Stream(s) = doc.get(crate::ObjRef::new(1, 0)) else { panic!() };
                (doc, s)
            };
            let (doc, s) = make(jpg);
            let get = |max, part, stop: &(dyn Fn() -> bool + Sync)| decode_image_cancellable(&doc, ImageSource::Stream(&s), None, Some(max), part, stop);
            let all = get((2000, 2000), None, &|| false).unwrap();
            let ncomp = colors.comps;
            let space = match ncomp { 1 => ColorSpace::Gray, 3 => ColorSpace::Rgb, _ => ColorSpace::Cmyk };
            let p = Params { w, h, bpc: 8, decode: space.default_decode(8), cs: Some(space), stencil: false, color_key: None };
            assert!(all.rgba == convert_rows(&p, &mut &samples[..], w, h, ncomp).unwrap().rgba, "{cs}");
            let j = crate::jpeg::Jpeg::new(jpg, Some((200, 150))).unwrap();
            let (sw, sh, small) = (j.w, j.h, j.many(0..j.h, &|| false).unwrap());
            let (tw, th) = target(sw, sh, Some((200, 150)));
            let less = Params { w: sw, h: sh, cs: p.cs.clone(), decode: p.decode.clone(), color_key: None, ..p };
            assert!(get((200, 150), None, &|| false).unwrap().rgba == convert_rows(&less, &mut &small[..], tw, th, ncomp).unwrap().rgba, "{cs}, smaller");
            for part in [[0.3, 0.4, 0.5, 0.6], [0.0, 0.0, 0.1, 0.1], [0.95, 0.9, 1.0, 1.0], [0.0, 0.02, 1.0, 0.98]] {
                let win = get((2000, 2000), Some(part), &|| false).unwrap();
                let (x, y) = ((win.part[0] * w as f64).round() as usize, (win.part[1] * h as f64).round() as usize);
                assert!(win.part[1] <= part[1] && win.part[3] >= part[3] && (win.height as usize) < h);
                for r in 0..win.height as usize {
                    let (a, b, n) = (r * win.width as usize * 4, ((y + r) * w + x) * 4, win.width as usize * 4);
                    assert!(win.rgba[a..a + n] == all.rgba[b..b + n], "{cs} {part:?} row {r}");
                }
            }
            // Given up on after some strips.
            for part in [None, Some([0.0, 0.02, 1.0, 0.98])] {
                let full = get((200, 150), part, &|| false).unwrap();
                for polls in 0..6 {
                    let left = std::sync::atomic::AtomicI32::new(polls);
                    let got = get((200, 150), part, &|| left.fetch_sub(1, Relaxed) <= 0);
                    assert!(got.is_none() || polls > 1 && got.unwrap().rgba == full.rgba, "{cs} after {polls}");
                }
            }
            // With a marker missing, it is still the picture the decoder makes of it.
            let at = jpg.windows(2).position(|b| b == [0xff, 0xd3]).unwrap();
            let mut bad = jpg.to_vec();
            bad.drain(at..at + 2);
            if let Some((_, _, v)) = crate::jpeg::decode(&bad, colors) {
                let (doc, s) = make(&bad);
                let got = decode_image(&doc, ImageSource::Stream(&s), None, Some((2000, 2000))).unwrap();
                assert!(got.rgba == convert_rows(&p, &mut &v[..], w, h, ncomp).unwrap().rgba, "{cs}, broken");
            }
        }
    }

    #[test]
    fn rgb_spans_match_general_filter_and_parallel_row_fragments() {
        let (w, h) = (1009, 491);
        let mut p = Params {
            w, h, bpc: 8, cs: Some(ColorSpace::Rgb), stencil: false,
            decode: vec![(0.0, 1.0); 3], color_key: None,
        };
        let mut state = 17u32;
        let pixels: Vec<u8> = (0..w * h * 3).map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        }).collect();
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&pixels).unwrap();
        let compressed = enc.finish().unwrap();
        for (tw, th) in [(1, 1), (31, 57), (w / 2, h), (w / 2 + 1, 100)] {
            let actual = convert_rows(&p, &mut &pixels[..], tw, th, 3).unwrap();
            let parallel = convert_parallel(&p, &compressed, tw, th, 3, &|_| {}, &|| false).unwrap();
            // An impossible color key keeps every sample opaque, but forces
            // the general RGBA path, including its original x coordinate map.
            p.color_key = Some(vec![(256, 256); 3]);
            let reference = convert_rows(&p, &mut &pixels[..], tw, th, 3).unwrap();
            p.color_key = None;
            assert!(actual.rgba == reference.rgba);
            assert!(parallel.rgba == reference.rgba);
            assert!(convert_samples(&p, &Samples::All(pixels.clone()), tw, th, 3, &|| false).unwrap().rgba == reference.rgba);
        }
    }
}
