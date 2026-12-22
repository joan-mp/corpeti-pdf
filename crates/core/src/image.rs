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

    // Some say they are larger than anything can be, and have next to nothing.
    if codec.is_none() && w.max(h) > MOST {
        return None;
    }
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

    /// What becomes of each value of images with one component, premultiplied.
    fn colors(&self) -> Option<Vec<[u8; 4]>> {
        let mut t = self.single_lut.clone()?;
        if let Some(&[(from, to), ..]) = self.p.color_key.as_deref() {
            t.iter_mut().zip(0..).filter(|(_, raw)| (from..=to).contains(raw)).for_each(|(c, _)| *c = [0; 4]);
        }
        premultiply(t.as_flattened_mut(), self.opaque);
        Some(t)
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
                let lut: &[[u8; 4]; 256] = lut.first_chunk().unwrap();
                for (o, &v) in rgba_row.as_chunks_mut().0.iter_mut().zip(&row[..w]) {
                    *o = lut[v as usize];
                }
            } else if bpc < 8 {
                let px = &mut rgba_row.as_chunks_mut().0[..w];
                match bpc {
                    1 => unpack::<1, 8>(row, lut, px),
                    2 => unpack::<2, 4>(row, lut, px),
                    4 => unpack::<4, 2>(row, lut, px),
                    _ => (0..w).for_each(|x| px[x] = lut[self.raw_at(row, x) as usize]),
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

/// Pixels out of a table, with `PER` of them in a byte.
fn unpack<const BITS: usize, const PER: usize>(row: &[u8], lut: &[[u8; 4]], px: &mut [[u8; 4]]) {
    let lut: &[[u8; 4]] = &lut[..1 << BITS];
    let of = |b: u8, i: usize| lut[(b >> (8 - BITS * (i + 1))) as usize & ((1 << BITS) - 1)];
    let (whole, rest) = px.as_chunks_mut::<PER>();
    for (o, &b) in whole.iter_mut().zip(row) {
        *o = std::array::from_fn(|i| of(b, i));
    }
    for (i, o) in rest.iter_mut().enumerate() {
        *o = of(row[whole.len()], i);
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
    bits: Option<Bits>,
    planes: Option<Planes>,
}

/// Images of bytes that stand for colors: each channel is added up by itself.
struct Planes {
    /// For each one that differs from others what the bytes stand for, and the
    /// sums of a row.
    each: Vec<([u8; 256], Vec<u16>)>,
    /// Which of those red, green, blue and alpha are.
    of: [usize; 4],
}

impl Planes {
    fn new(conv: &RowConv) -> Option<Planes> {
        if conv.bpc != 8 {
            return None;
        }
        let colors = conv.colors()?;
        let mut each: Vec<([u8; 256], Vec<u16>)> = Vec::new();
        let of = std::array::from_fn(|c| {
            let t = std::array::from_fn(|i| colors[i][c]);
            each.iter().position(|e| e.0 == t).unwrap_or_else(|| {
                each.push((t, vec![0; conv.w]));
                each.len() - 1
            })
        });
        Some(Planes { each, of })
    }

    fn add(&mut self, row: &[u8]) {
        for (table, sums) in &mut self.each {
            // Without these instructions nothing is done before the rest.
            #[cfg_attr(not(all(target_arch = "x86_64", target_feature = "avx512vbmi", target_feature = "avx512bw")), allow(unused_mut))]
            let mut done = 0;
            #[cfg(all(target_arch = "x86_64", target_feature = "avx512vbmi", target_feature = "avx512bw"))]
            // SAFETY: the block is only there with these instructions, and
            // what is loaded and stored are whole chunks of 64.
            unsafe {
                use std::arch::x86_64::*;
                let t: [__m512i; 4] = std::array::from_fn(|i| _mm512_loadu_si512(table[i * 64..][..64].as_ptr().cast()));
                for (row, sums) in row.as_chunks::<64>().0.iter().zip(sums.as_chunks_mut::<64>().0) {
                    let v = _mm512_loadu_si512(row.as_ptr().cast());
                    let (low, high) = (_mm512_permutex2var_epi8(t[0], v, t[1]), _mm512_permutex2var_epi8(t[2], v, t[3]));
                    let v = _mm512_mask_blend_epi8(_mm512_movepi8_mask(v), low, high);
                    let halves = [_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64::<1>(v)];
                    for (half, sums) in halves.into_iter().zip(sums.as_chunks_mut::<32>().0) {
                        let p = sums.as_mut_ptr().cast();
                        _mm512_storeu_si512(p, _mm512_add_epi16(_mm512_loadu_si512(p), _mm512_cvtepu8_epi16(half)));
                    }
                    done += 64;
                }
            }
            for (s, &v) in sums[done..].iter_mut().zip(&row[done..]) {
                *s += table[v as usize] as u16;
            }
        }
    }
}

/// Images of one bit are not converted for that: it is enough to count.
struct Bits {
    /// What zeros and ones add, premultiplied.
    each: [[u8; 4]; 2],
    /// For each output pixel, how many ones there are so far.
    ones: Vec<u32>,
    /// A row, with some bytes to spare behind it.
    row: Vec<u8>,
}

impl Bits {
    fn new(conv: &RowConv, spans: &[usize]) -> Option<Bits> {
        if conv.bpc != 1 {
            return None;
        }
        let colors = conv.colors()?;
        Some(Bits { each: [colors[0], colors[1]], ones: vec![0; spans.len() - 1], row: vec![0; conv.row_bytes + 8] })
    }

    fn add(&mut self, row: &[u8], spans: &[usize]) {
        let n = self.row.len() - 8;
        self.row[..n].copy_from_slice(&row[..n]);
        for (sum, span) in self.ones.iter_mut().zip(spans.windows(2)) {
            let (mut from, to) = (span[0], span[1]);
            // What is loaded begins up to 7 bits before.
            while from < to {
                let n = (to - from).min(56);
                let v = u64::from_be_bytes(*self.row[from / 8..].first_chunk().unwrap());
                *sum += (v << (from % 8) >> (64 - n)).count_ones();
                from += n;
            }
        }
    }
}

/// Output pixel j of tw begins at ceil(j * w / tw): pixel x goes to
/// floor(x * tw / w).
fn spans(w: usize, tw: usize) -> Vec<usize> {
    (0..=tw).map(|x| (x * w).div_ceil(tw)).collect()
}

impl<'a> Shrink<'a> {
    fn new(conv: &'a RowConv<'a>, spans: &'a [usize]) -> Shrink<'a> {
        let raw = conv.fast_rgb && conv.opaque && conv.ncomp == 3;
        let bits = Bits::new(conv, spans);
        let planes = Planes::new(conv);
        let (rgba, sums) = match raw {
            _ if bits.is_some() || planes.is_some() => (0, 0),
            true => (0, conv.w * 3),
            _ => (conv.w * 4, conv.w * 4),
        };
        Shrink { conv, spans, raw, rgba: vec![0; rgba], sums: vec![0; sums], rows: 0, bits, planes }
    }

    /// Another row for the output row of `acc`.
    fn add(&mut self, row: &[u8], acc: &mut [u32]) {
        if let Some(bits) = &mut self.bits {
            self.rows += 1;
            return bits.add(row, self.spans);
        }
        if self.rows == 257 {
            self.settle(acc);
        }
        self.rows += 1;
        if let Some(planes) = &mut self.planes {
            return planes.add(row);
        }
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
        if let Some(bits) = &mut self.bits {
            for ((a, span), ones) in acc.as_chunks_mut::<5>().0.iter_mut().zip(self.spans.windows(2)).zip(&mut bits.ones) {
                let n = (span[1] - span[0]) as u32 * self.rows;
                let ones = std::mem::take(ones);
                let [zero, one] = bits.each;
                (0..4).for_each(|c| a[c] += ones * one[c] as u32 + (n - ones) * zero[c] as u32);
                a[4] += n;
            }
            self.rows = 0;
            return;
        }
        if let Some(planes) = &mut self.planes {
            for (a, span) in acc.as_chunks_mut::<5>().0.iter_mut().zip(self.spans.windows(2)) {
                let mut t = [0u32; 4];
                for (t, (_, sums)) in t.iter_mut().zip(&planes.each) {
                    *t = sums[span[0]..span[1]].iter().map(|&s| s as u32).sum();
                }
                (0..4).for_each(|c| a[c] += t[planes.of[c]]);
                a[4] += (span[1] - span[0]) as u32 * self.rows;
            }
            planes.each.iter_mut().for_each(|p| p.1.fill(0));
            self.rows = 0;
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

/// Averages of an output row.
fn flush_row(acc: &[u32], out: &mut [u8]) {
    // Times 2^40 / n, a little too large: for averages of bytes that makes
    // no difference up to 65535 of them.
    let mut last = (0u32, 0u64);
    for (o, a) in out.as_chunks_mut::<4>().0.iter_mut().zip(acc.as_chunks::<5>().0) {
        let n = a[4].max(1);
        if n > 65535 {
            (0..4).for_each(|c| o[c] = (a[c] / n) as u8);
            continue;
        }
        if n != last.0 {
            last = (n, (1u64 << 40) / n as u64 + 1);
        }
        (0..4).for_each(|c| o[c] = ((a[c] as u64 * last.1) >> 40) as u8);
    }
}

/// Pixels on a side.
const MOST: usize = 1 << 26;

/// Bytes of rows read before they are converted, while the next are read.
const BATCH: usize = 4 << 20;

/// Rows as they come, converted on other cores.
fn convert_rows(p: &Params, r: &mut dyn Read, tw: usize, th: usize, ncomp: usize) -> Option<DecodedImage> {
    let h = p.h;
    let conv = RowConv::new(p, ncomp);
    let rb = conv.row_bytes;
    if rb == 0 {
        return None;
    }
    let size = Size { spans: spans(p.w, tw), w: p.w, h, tw, th };
    let mut out = vec![0u8; tw * th * 4];
    let lines = (BATCH / rb * th / h).clamp(1, th);
    let (mut now, mut next) = (Vec::new(), Vec::new());
    // As much as there is of the rows for some lines.
    let mut read = |b: usize, to: &mut Vec<u8>| {
        let rows = size.first(b * lines)..size.first(((b + 1) * lines).min(th));
        to.clear();
        let _ = r.take((rows.len() * rb) as u64).read_to_end(to);
        to.len() == rows.len() * rb
    };
    let mut more = read(0, &mut now);
    if now.is_empty() {
        return None;
    }
    for (b, part) in out.chunks_mut(lines * tw * 4).enumerate() {
        if now.is_empty() {
            break;
        }
        rayon::in_place_scope(|s| {
            let (conv, size, data) = (&conv, &size, &now);
            let mut go = move || convert_lines(conv, size, data, b * lines, part);
            next.clear();
            if more && (b + 1) * lines < th {
                s.spawn(move |_| go());
                more = read(b + 1, &mut next);
            } else {
                go();
            }
        });
        std::mem::swap(&mut now, &mut next);
    }
    Some(DecodedImage { width: tw as u32, height: th as u32, rgba: out, stencil: p.stencil, interpolate: false, part: WHOLE })
}

/// How large an image is, and how large it is to be.
struct Size {
    spans: Vec<usize>,
    w: usize,
    h: usize,
    tw: usize,
    th: usize,
}

impl Size {
    /// The first row that goes into line `oy`.
    fn first(&self, oy: usize) -> usize {
        (oy * self.h).div_ceil(self.th)
    }
    /// Lines for one core at a time.
    fn grain(&self) -> usize {
        (300_000 * self.th / (self.w * self.h)).clamp(1, self.th)
    }
}

/// Lines from `first` on, out of rows that begin with the first of those.
fn convert_lines(conv: &RowConv, size: &Size, data: &[u8], first: usize, out: &mut [u8]) {
    use rayon::prelude::*;
    let (grain, line, top) = (size.grain(), size.tw * 4, size.first(first));
    let one = |(b, out): (usize, &mut [u8])| {
        let from = first + b * grain;
        let mut lines = Lines::new(conv, size, from, out);
        let mut short = Vec::new();
        for y in size.first(from)..size.first(from + lines.out.len() / line) {
            let Some(row) = row_of(data, y - top, conv.row_bytes, &mut short) else { break };
            lines.put(y, row);
        }
        lines.end();
    };
    if out.len() <= grain * line {
        return one((0, out));
    }
    out.par_chunks_mut(grain * line).enumerate().for_each(one);
}

/// Some lines of an image that is converted, and shrunk if it has to be.
struct Lines<'a> {
    conv: &'a RowConv<'a>,
    size: &'a Size,
    sum: Option<(Shrink<'a>, Vec<u32>)>,
    first: usize,
    oy: usize,
    out: &'a mut [u8],
}

impl<'a> Lines<'a> {
    fn new(conv: &'a RowConv<'a>, size: &'a Size, first: usize, out: &'a mut [u8]) -> Lines<'a> {
        let same = size.tw == size.w && size.th == size.h;
        let sum = (!same).then(|| (Shrink::new(conv, &size.spans), vec![0u32; size.tw * 5]));
        Lines { conv, size, sum, first, oy: first, out }
    }
    fn put(&mut self, y: usize, row: &[u8]) {
        let line = &mut self.out[(self.oy - self.first) * self.size.tw * 4..][..self.size.tw * 4];
        if let Some((sum, acc)) = &mut self.sum {
            sum.add(row, acc);
            if y + 1 < self.size.first(self.oy + 1) {
                return;
            }
            sum.settle(acc);
            flush_row(acc, line);
            acc.fill(0);
        } else {
            self.conv.convert(row, line);
        }
        self.oy += 1;
    }
    /// What there is of a line, if the data ended in it.
    fn end(self) {
        let line = self.size.tw * 4;
        match self.sum {
            Some((mut sum, mut acc)) if self.oy < self.first + self.out.len() / line => {
                sum.settle(&mut acc);
                flush_row(&acc, &mut self.out[(self.oy - self.first) * line..][..line]);
            }
            Some(_) => {}
            None => premultiply(self.out, self.conv.opaque),
        }
    }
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
    let (w, h) = (p.w, p.h);
    let conv = RowConv::new(p, ncomp);
    if conv.row_bytes == 0 || matches!(from, Samples::All(d) if d.is_empty()) {
        return None;
    }
    let size = Size { spans: spans(w, tw), w, h, tw, th };
    let mut out = vec![0u8; tw * th * 4];
    match from {
        Samples::All(d) => convert_lines(&conv, &size, d, 0, &mut out),
        Samples::Rows(j, broken) => {
            // Output rows for one core at a time.
            let rows = (j.grain() * th).div_ceil(h).clamp(1, th);
            let band = |b: usize, out: &mut [u8]| {
                if broken.load(Relaxed) || cancel() {
                    return;
                }
                let first = b * rows;
                let want = size.first(first)..size.first(first + out.len() / (tw * 4));
                let mut lines = Lines::new(&conv, &size, first, out);
                if j.each(want, &mut |y: usize, row: &[u8]| lines.put(y, row)).is_none() {
                    return broken.store(true, Relaxed);
                }
                lines.end();
            };
            _ = crate::jpeg::in_order(out.chunks_mut(rows * tw * 4), |b, out| Some(band(b, out)));
        }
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
    use crate::hash::HashMap;
    use std::sync::Mutex;
    let (w, h) = (p.w, p.h);
    let conv = RowConv::new(p, ncomp);
    let rb = conv.row_bytes;
    if rb == 0 {
        return None;
    }
    let size = Size { spans: spans(w, tw), w, h, tw, th };
    let mut out = vec![0u8; tw * th * 4];
    let lines: Vec<Mutex<&mut [u8]>> = out.chunks_mut(tw * 4).map(Mutex::new).collect();
    // Lines that got some of their rows so far: what they add up to, and how
    // many rows that is.
    let begun: Mutex<HashMap<usize, (Vec<u32>, usize)>> = Mutex::new(HashMap::default());
    // Rows split across pieces: assembled here.
    let partial: Mutex<HashMap<usize, (Vec<u8>, usize)>> = Mutex::new(HashMap::default());
    let total_rows_bytes = (rb * h) as u64;
    let process = |rows: &mut dyn Iterator<Item = (usize, &[u8])>| {
        let mut sum = Shrink::new(&conv, &size.spans);
        let mut acc = vec![0u32; tw * 5];
        let end = |sum: &mut Shrink, acc: &mut Vec<u32>, oy: usize, n: usize| {
            sum.settle(acc);
            let all = size.first(oy + 1) - size.first(oy);
            if n < all {
                let mut g = begun.lock().unwrap();
                let Some((has, rows)) = g.get_mut(&oy) else {
                    g.insert(oy, (std::mem::replace(acc, vec![0; tw * 5]), n));
                    return;
                };
                has.iter_mut().zip(acc.iter()).for_each(|(a, b)| *a += b);
                *rows += n;
                if *rows < all {
                    return acc.fill(0);
                }
                (*acc, _) = g.remove(&oy).unwrap();
            }
            flush_row(acc, &mut lines[oy].lock().unwrap());
            acc.fill(0);
        };
        let mut now = None;
        for (y, row) in rows {
            let oy = y * th / h;
            now = match now {
                Some((o, n)) if o == oy => Some((o, n + 1)),
                o => {
                    if let Some((o, n)) = o {
                        end(&mut sum, &mut acc, o, n);
                    }
                    Some((oy, 1))
                }
            };
            sum.add(row, &mut acc);
        }
        if let Some((o, n)) = now {
            end(&mut sum, &mut acc, o, n);
        }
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
    let default_chunk = (data.len() / 256).clamp(512usize << 10, 1usize << 20);
    let chunk = std::env::var("CORPETI_INFLATE_CHUNK").ok().and_then(|v| v.parse().ok()).unwrap_or(default_chunk);
    crate::inflate::inflate_parallel_each(data, chunk, &sink, release, cancel);
    if cancel() {
        return None;
    }
    // Truncated streams: incomplete rows still count with what arrived.
    for (y, (row, _)) in partial.into_inner().unwrap() {
        process(&mut std::iter::once((y, &row[..])));
    }
    for (oy, (acc, _)) in begun.into_inner().unwrap() {
        flush_row(&acc, &mut lines[oy].lock().unwrap());
    }
    drop(lines);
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
    use rayon::prelude::*;
    let mut out = vec![0u8; w * h * 4];
    out.par_chunks_mut(w * 4).zip(&ay).with_min_len(16).for_each(|(out, &(y0, y1, fy))| {
        for (o, &(x0, x1, fx)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&ax) {
            let (a, b, c, d) = (src[y0 * iw + x0], src[y0 * iw + x1], src[y1 * iw + x0], src[y1 * iw + x1]);
            for k in 0..4 {
                let top = a[k] as u32 * (256 - fx) + b[k] as u32 * fx;
                let bot = c[k] as u32 * (256 - fx) + d[k] as u32 * fx;
                o[k] = ((top * (256 - fy) + bot * fy + 32768) >> 16) as u8;
            }
        }
    });
    (img.width, img.height, img.rgba) = (w as u32, h as u32, out);
}

/// Multiply `img` alpha by the luminance (or stencil alpha) of `mask`, resampled.
fn apply_alpha(img: &mut DecodedImage, mask: &DecodedImage, stencil: bool) {
    let (w, h) = (img.width as usize, img.height as usize);
    let (mw, mh) = (mask.width as usize, mask.height as usize);
    // Of a stencil its alpha, 255 where the image is painted; of a gray mask
    // any color, they are the same.
    let c = if stencil || mask.stencil { 3 } else { 0 };
    let from: Vec<usize> = (0..w).map(|x| (x * mw / w).min(mw - 1)).collect();
    use rayon::prelude::*;
    img.rgba.par_chunks_mut(w * 4).with_min_len(16).enumerate().for_each(|(y, row)| {
        let m = &mask.rgba[(y * mh / h).min(mh - 1) * mw * 4..][..mw * 4];
        let mul = |p: &mut [u8; 4], a: u8| p.iter_mut().for_each(|c| *c = (*c as u32 * a as u32 / 255) as u8);
        let row = row.as_chunks_mut::<4>().0;
        let m = m.as_chunks::<4>().0;
        if mw == w {
            row.iter_mut().zip(m).for_each(|(p, m)| mul(p, m[c]));
        } else {
            row.iter_mut().zip(&from).for_each(|(p, &x)| mul(p, m[x][c]));
        }
    });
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

    /// Images with few bits or a palette, pixel by pixel.
    #[test]
    fn few_colors_add_up() {
        let mut state = 3u32;
        let mut noise = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        };
        for bpc in [1, 2, 4, 8, 16] {
            for kind in 0..5 {
                let (w, h) = ([1009, 64, 7][kind % 3], 530);
                let top = ((1u32 << bpc.min(8)) - 1) as f64;
                let colors: Vec<u8> = (0..768).map(|_| noise()).collect();
                let space = match kind {
                    3 if bpc <= 8 => ColorSpace::Indexed { base: Arc::new(ColorSpace::Rgb), hival: top as usize, lookup: colors.into() },
                    _ => ColorSpace::Gray,
                };
                let decode = match kind { 1 => vec![(1.0, 0.0)], 3 if bpc <= 8 => vec![(0.0, top)], _ => vec![(0.0, 1.0)] };
                let stencil = bpc == 1 && kind == 2;
                let color_key = (kind == 4).then(|| vec![(top as u32 / 2, top as u32)]);
                let p = Params { w, h, bpc: bpc as u32, cs: (!stencil).then_some(space), decode, stencil, color_key };
                let conv = RowConv::new(&p, 1);
                let data: Vec<u8> = (0..conv.row_bytes * h).map(|i| if i / conv.row_bytes > 400 { 255 } else { noise() }).collect();
                let pixel = |x: usize, y: usize| {
                    let raw = conv.raw_at(&data[y * conv.row_bytes..], x);
                    let gone = p.color_key.as_ref().is_some_and(|k| (k[0].0..=k[0].1).contains(&raw));
                    let mut c = if gone { [0; 4] } else { conv.single_lut.as_ref().unwrap()[raw as usize] };
                    premultiply(&mut c, conv.opaque);
                    c
                };
                for (tw, th) in [(w, h), (1, 1), (w / 2 + 1, h), (w / 7 + 1, 3), (w, 100)] {
                    let mut acc = vec![0u64; tw * th * 5];
                    for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
                        let (a, c) = (&mut acc[(y * th / h * tw + x * tw / w) * 5..][..5], pixel(x, y));
                        (0..4).for_each(|i| a[i] += c[i] as u64);
                        a[4] += 1;
                    }
                    let want: Vec<u8> = acc.chunks(5).flat_map(|a| (0..4).map(|i| (a[i] / a[4]) as u8)).collect();
                    let got = convert_rows(&p, &mut &data[..], tw, th, 1).unwrap().rgba;
                    assert!(got == want, "{bpc} bits, kind {kind}, {tw} x {th}");
                }
            }
        }
    }

    #[test]
    fn averages_are_exact() {
        for n in (1..3000u32).chain([4096, 10007, 43690, 65521, 65535, 65536, 1 << 20]) {
            for k in (0..255u32).step_by(if n < 300 { 1 } else { 50 }) {
                let a = [k * n, k * n + n - 1, 255 * n, (k + 1) * n - n / 2 - 1, n];
                let mut o = [0u8; 4];
                flush_row(&a, &mut o);
                assert_eq!(o.map(|o| o as u32), [a[0] / n, a[1] / n, a[2] / n, a[3] / n], "{a:?}");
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
