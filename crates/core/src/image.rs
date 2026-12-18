//! Image XObjects and inline images, decoded straight to premultiplied RGBA
//! at (at most) the resolution they will be displayed at. Raw sample streams
//! are box-filtered while they are inflated, so a 6 GB image is never resident.

use crate::color::ColorSpace;
use crate::document::Document;
use crate::filters::{Filter, FilterSpec};
use crate::object::{Dict, Object, Stream};
use std::io::Read;
use std::sync::Arc;

pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, top row first. For stencil masks only alpha matters.
    pub rgba: Vec<u8>,
    pub stencil: bool,
}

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
                let f = match f.as_name() {
                    Some(b"AHx") => Object::name("ASCIIHexDecode"),
                    Some(b"A85") => Object::name("ASCII85Decode"),
                    Some(b"LZW") => Object::name("LZWDecode"),
                    Some(b"Fl") => Object::name("FlateDecode"),
                    Some(b"RL") => Object::name("RunLengthDecode"),
                    Some(b"CCF") => Object::name("CCITTFaxDecode"),
                    Some(b"DCT") => Object::name("DCTDecode"),
                    _ => f.clone(),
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

    // Decode the base image.
    let (tw, th) = target(w, h, max);
    let mut img = match codec.as_ref().map(|c| c.filter) {
        Some(Filter::Dct) | Some(Filter::Jpx) | Some(Filter::Jbig2) | Some(Filter::Ccitt) => {
            let codec = codec.clone().unwrap();
            let data = read_codec_input(doc, &src, &chain)?;
            let (cw, ch, comps, samples) = decode_codec(doc, &codec, &data, &p, dict)?;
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
            p.bpc = 8;
            let (tw, th) = target(cw, ch, max);
            convert_rows(&p, &mut std::io::Cursor::new(samples), tw, th, comps)?
        }
        _ => {
            let mut reader: Box<dyn Read + Send + '_> = match &src {
                ImageSource::Stream(s) => doc.stream_reader(s).0,
                ImageSource::Inline(_, data) => {
                    crate::filters::apply_chain(Box::new(*data), &chain).0
                }
            };
            convert_rows(&p, &mut reader, tw, th, if p.stencil { 1 } else { ncomp_cs })?
        }
    };

    // Soft mask / stencil mask.
    if !p.stencil {
        if let Some(sm) = r(dict.get("SMask")).and_then(|o| o.as_stream().cloned()) {
            if let Some(m) = decode_image(doc, ImageSource::Stream(&sm), resources, Some((img.width, img.height))) {
                apply_alpha(&mut img, &m, false);
            }
        } else if let Some(Object::Stream(ms)) = r(dict.get("Mask")) {
            if let Some(m) = decode_image(doc, ImageSource::Stream(&ms), resources, Some((img.width, img.height))) {
                // Stencil mask: alpha = painted where sample says so.
                apply_alpha(&mut img, &m, true);
            }
        }
    }
    Some(img)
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
fn decode_codec(doc: &Document, codec: &FilterSpec, data: &[u8], p: &Params, dict: &Dict) -> Option<(usize, usize, usize, Vec<u8>)> {
    match codec.filter {
        Filter::Dct => {
            use zune_core::bytestream::ZCursor;
            use zune_core::colorspace::ColorSpace as ZC;
            use zune_core::options::DecoderOptions;
            let mut dec = zune_jpeg::JpegDecoder::new(ZCursor::new(data));
            dec.decode_headers().ok()?;
            let input = dec.input_colorspace()?;
            let out = match input {
                ZC::Luma => ZC::Luma,
                ZC::CMYK | ZC::YCCK => ZC::CMYK,
                _ => ZC::RGB,
            };
            let opts = DecoderOptions::default()
                .jpeg_set_out_colorspace(out)
                .set_max_width(1 << 17)
                .set_max_height(1 << 17)
                .set_strict_mode(false);
            let mut dec = zune_jpeg::JpegDecoder::new(ZCursor::new(data));
            dec.set_options(opts);
            let mut px = dec.decode().ok()?;
            let info = dec.info()?;
            let comps = match out {
                ZC::Luma => 1,
                ZC::CMYK => 4,
                _ => 3,
            };
            if comps == 4 {
                // Adobe CMYK JPEGs store inverted values.
                let adobe = crate::parse::find(&data[..data.len().min(1 << 16)], b"Adobe", 0).is_some();
                let explicit_decode = dict.get("Decode").is_some() || dict.get("D").is_some();
                if adobe && !explicit_decode {
                    for v in px.iter_mut() {
                        *v = 255 - *v;
                    }
                }
            }
            Some((info.width as usize, info.height as usize, comps, px))
        }
        Filter::Jpx => {
            let settings = hayro_jpeg2000::DecodeSettings::default();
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
            let _ = p;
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
fn convert_rows(p: &Params, r: &mut dyn Read, tw: usize, th: usize, ncomp: usize) -> Option<DecodedImage> {
    let (w, h) = (p.w, p.h);
    let bpc = p.bpc.clamp(1, 16) as usize;
    let row_bytes = (w * ncomp * bpc).div_ceil(8);
    let maxv = ((1u32 << bpc) - 1) as f64;

    // Per-component lookup: raw sample -> decoded component value.
    let lut_size = 1usize << bpc.min(8);
    let decode_val = |c: usize, raw: u32| -> f64 {
        let (d0, d1) = p.decode.get(c).copied().unwrap_or((0.0, 1.0));
        let v = if bpc > 8 { raw as f64 / 255.0 * maxv } else { raw as f64 };
        d0 + v * (d1 - d0) / maxv
    };

    // Fast single-channel LUT (gray, indexed, separation, stencil): raw -> rgba.
    let single_lut: Option<Vec<[u8; 4]>> = if ncomp == 1 {
        let mut t = vec![[0u8; 4]; lut_size];
        for (raw, e) in t.iter_mut().enumerate() {
            let raw_v = raw as u32;
            if p.stencil {
                // 0 = paint (alpha 255) unless Decode is [1 0].
                let v = decode_val(0, raw_v);
                let a = if v < 0.5 { 255 } else { 0 };
                *e = [0, 0, 0, a];
            } else {
                let cs = p.cs.as_ref().unwrap_or(&ColorSpace::Gray);
                let rgb = cs.to_rgb(&[decode_val(0, raw_v)]);
                *e = [(rgb[0] * 255.0 + 0.5) as u8, (rgb[1] * 255.0 + 0.5) as u8, (rgb[2] * 255.0 + 0.5) as u8, 255];
            }
        }
        Some(t)
    } else {
        None
    };
    let cs = p.cs.clone().unwrap_or(ColorSpace::Gray);
    let identity_decode = p.decode.iter().all(|&(a, b)| a == 0.0 && b == 1.0);
    let fast_rgb = bpc == 8 && matches!(cs, ColorSpace::Rgb) && identity_decode;
    let fast_cmyk = bpc == 8 && matches!(cs, ColorSpace::Cmyk) && identity_decode;

    let mut row = vec![0u8; row_bytes];
    let mut rgba_row = vec![0u8; w * 4];
    // Accumulators for the current output row.
    let downsample = tw != w || th != h;
    let mut acc: Vec<u32> = if downsample { vec![0; tw * 5] } else { Vec::new() };
    let mut out = vec![0u8; tw * th * 4];
    let mut cur_out_y = 0usize;
    let xmap: Vec<u32> = (0..w).map(|x| ((x * tw) / w) as u32).collect();
    let mut comps = [0f64; 32];

    let flush = |acc: &mut Vec<u32>, out: &mut Vec<u8>, oy: usize| {
        for ox in 0..tw {
            let a = &mut acc[ox * 5..ox * 5 + 5];
            let n = a[4].max(1);
            let o = (oy * tw + ox) * 4;
            out[o] = (a[0] / n) as u8;
            out[o + 1] = (a[1] / n) as u8;
            out[o + 2] = (a[2] / n) as u8;
            out[o + 3] = (a[3] / n) as u8;
            a.fill(0);
        }
    };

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
        // Convert to RGBA (premultiplied; colors are opaque so far).
        if fast_rgb {
            for x in 0..w {
                rgba_row[x * 4..x * 4 + 3].copy_from_slice(&row[x * 3..x * 3 + 3]);
                rgba_row[x * 4 + 3] = 255;
            }
        } else if fast_cmyk {
            for x in 0..w {
                let c = &row[x * 4..x * 4 + 4];
                let k = 255 - c[3] as u32;
                rgba_row[x * 4] = ((255 - c[0] as u32) * k / 255) as u8;
                rgba_row[x * 4 + 1] = ((255 - c[1] as u32) * k / 255) as u8;
                rgba_row[x * 4 + 2] = ((255 - c[2] as u32) * k / 255) as u8;
                rgba_row[x * 4 + 3] = 255;
            }
        } else if let Some(lut) = &single_lut {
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
            for x in 0..w {
                let mut raws = [0u32; 32];
                for c in 0..ncomp.min(32) {
                    let idx = x * ncomp + c;
                    let raw = match bpc {
                        8 => row[idx] as u32,
                        16 => row[idx * 2] as u32,
                        _ => {
                            let bit = idx * bpc;
                            let mut v = 0u32;
                            for k in 0..bpc {
                                let b = bit + k;
                                v = v << 1 | ((row[b / 8] >> (7 - b % 8)) & 1) as u32;
                            }
                            v
                        }
                    };
                    raws[c] = raw;
                    comps[c] = decode_val(c, raw);
                }
                let rgb = cs.to_rgb(&comps[..ncomp.min(32)]);
                let o = x * 4;
                rgba_row[o] = (rgb[0] * 255.0 + 0.5) as u8;
                rgba_row[o + 1] = (rgb[1] * 255.0 + 0.5) as u8;
                rgba_row[o + 2] = (rgb[2] * 255.0 + 0.5) as u8;
                rgba_row[o + 3] = 255;
                if let Some(ck) = &p.color_key {
                    if ck.len() >= ncomp && (0..ncomp).all(|c| raws[c] >= ck[c].0 && raws[c] <= ck[c].1) {
                        rgba_row[o..o + 4].fill(0);
                    }
                }
            }
        }
        if p.color_key.is_some() && (single_lut.is_some() || fast_rgb || fast_cmyk) {
            // Color key on the fast paths: re-check raw samples.
            let ck = p.color_key.as_ref().unwrap();
            for x in 0..w {
                let ok = (0..ncomp).all(|c| {
                    let idx = x * ncomp + c;
                    let raw = if bpc == 8 { row[idx] as u32 } else {
                        let bit = idx * bpc;
                        let mut v = 0u32;
                        for k in 0..bpc { let b = bit + k; v = v << 1 | ((row[b / 8] >> (7 - b % 8)) & 1) as u32; }
                        v
                    };
                    ck.get(c).map(|r| raw >= r.0 && raw <= r.1).unwrap_or(false)
                });
                if ok {
                    rgba_row[x * 4..x * 4 + 4].fill(0);
                }
            }
        }
        if !downsample {
            out[y * w * 4..(y + 1) * w * 4].copy_from_slice(&rgba_row);
            continue;
        }
        let oy = (y * th) / h;
        if oy != cur_out_y {
            flush(&mut acc, &mut out, cur_out_y);
            cur_out_y = oy;
        }
        for x in 0..w {
            let ox = xmap[x] as usize;
            let a = &mut acc[ox * 5..ox * 5 + 5];
            let s = &rgba_row[x * 4..x * 4 + 4];
            let al = s[3] as u32;
            // Accumulate premultiplied.
            a[0] += s[0] as u32 * al / 255;
            a[1] += s[1] as u32 * al / 255;
            a[2] += s[2] as u32 * al / 255;
            a[3] += al;
            a[4] += 1;
        }
    }
    if downsample {
        flush(&mut acc, &mut out, cur_out_y);
    } else {
        // Premultiply.
        for px in out.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a != 255 {
                px[0] = (px[0] as u32 * a / 255) as u8;
                px[1] = (px[1] as u32 * a / 255) as u8;
                px[2] = (px[2] as u32 * a / 255) as u8;
            }
        }
    }
    Some(DecodedImage { width: tw as u32, height: th as u32, rgba: out, stencil: p.stencil })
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
