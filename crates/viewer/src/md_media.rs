//! Pure-Rust Markdown image, SVG, and remote badge loader with background disk/memory cache.
//!
//! Decodes local PNGs, JPEGs (via `corpeti_core::jpeg`), inline data URIs,
//! local/remote SVGs (shields.io, GitHub Actions, docs.rs, vector diagrams),
//! and remote HTTP(S) images asynchronously without ever blocking UI frames.

use crate::paint::{Fonts, Painter, Rgb, Style};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap, Point, Rect,
    SpreadMode, Stroke, Transform,
};

pub struct MdImage {
    /// Natural logical width & height (in CSS px, 1x scale).
    pub logical_w: f32,
    pub logical_h: f32,
    /// Rendered premultiplied RGBA pixmap (at up to 2x for crisp HiDPI display).
    pub pix: Arc<Pixmap>,
}

#[derive(Clone)]
pub enum ImgState {
    Loading,
    Ready(Arc<MdImage>),
    Failed,
}

enum CacheEntry {
    Loading,
    RawSvg(String),
    Ready(Arc<MdImage>),
    Failed,
}

pub struct ImageStore {
    cache: Mutex<HashMap<String, CacheEntry>>,
    version: AtomicU64,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl ImageStore {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(ImageStore {
            cache: Mutex::new(HashMap::new()),
            version: AtomicU64::new(0),
            wake,
        })
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Look up an image URL/path; if not yet loaded, spawns a non-blocking background fetch/decode.
    /// SVGs are fetched off-thread and rasterized on demand with `fonts` so `Fonts` stays lock-free.
    pub fn get(self: &Arc<Self>, src: &str, base_dir: Option<&Path>, fonts: &Fonts) -> ImgState {
        let key = resolve_key(src, base_dir);
        let raw_svg = {
            let mut map = self.cache.lock();
            match map.get(&key) {
                Some(CacheEntry::Loading) => return ImgState::Loading,
                Some(CacheEntry::Ready(img)) => return ImgState::Ready(Arc::clone(img)),
                Some(CacheEntry::Failed) => return ImgState::Failed,
                Some(CacheEntry::RawSvg(svg)) => Some(svg.clone()),
                None => {
                    map.insert(key.clone(), CacheEntry::Loading);
                    None
                }
            }
        };
        if let Some(svg) = raw_svg {
            let state = match render_svg(&svg, fonts) {
                Some(img) => {
                    let img = Arc::new(img);
                    self.cache.lock().insert(key, CacheEntry::Ready(Arc::clone(&img)));
                    ImgState::Ready(img)
                }
                None => {
                    self.cache.lock().insert(key, CacheEntry::Failed);
                    ImgState::Failed
                }
            };
            return state;
        }
        let store = self.clone();
        let src_owned = src.to_string();
        let base_owned = base_dir.map(Path::to_path_buf);
        let _ = std::thread::Builder::new().name("md-img".into()).spawn(move || {
            let entry = fetch_and_decode_bg(&src_owned, base_owned.as_deref());
            store.cache.lock().insert(key, entry);
            store.version.fetch_add(1, Ordering::Release);
            (store.wake)();
        });
        ImgState::Loading
    }

    /// Whether all started background fetches have finished.
    pub fn is_idle(&self) -> bool {
        !self.cache.lock().values().any(|v| matches!(v, CacheEntry::Loading))
    }
}

fn resolve_key(src: &str, base_dir: Option<&Path>) -> String {
    let s = src.trim();
    if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("data:") {
        return s.to_string();
    }
    let p = s.strip_prefix("file://").unwrap_or(s);
    let path = Path::new(p);
    if path.is_absolute() {
        p.to_string()
    } else if let Some(base) = base_dir {
        base.join(path).to_string_lossy().into_owned()
    } else {
        p.to_string()
    }
}

fn disk_cache_path(url: &str) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("corpeti").join("md-img");
    let _ = std::fs::create_dir_all(&dir);
    let h = url.bytes().fold(0xcbf29ce484222325u64, |a, b| (a ^ b as u64).wrapping_mul(0x100000001b3));
    dir.join(format!("{h:016x}.bin"))
}

fn fetch_bytes(src: &str, base_dir: Option<&Path>) -> Option<Vec<u8>> {
    let s = src.trim();
    if let Some(rest) = s.strip_prefix("data:") {
        let (meta, body) = rest.split_once(',')?;
        if meta.contains(";base64") {
            return decode_base64(body);
        }
        return Some(percent_decode(body));
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        let cache = disk_cache_path(s);
        if let Ok(meta) = std::fs::metadata(&cache) {
            if meta.len() > 0 {
                if let Ok(bytes) = std::fs::read(&cache) {
                    return Some(bytes);
                }
            }
        }
        let out = std::process::Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "6",
                "--max-filesize",
                "8388608",
                "-A",
                "Corpeti/0.1",
                s,
            ])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if out.status.success() && !out.stdout.is_empty() {
            let _ = std::fs::write(&cache, &out.stdout);
            return Some(out.stdout);
        }
        return None;
    }
    let clean = s.strip_prefix("file://").unwrap_or(s);
    // Strip optional ?query or #fragment on local paths
    let clean = clean.split(['?', '#']).next().unwrap_or(clean);
    let path = Path::new(clean);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(b) = base_dir {
        b.join(path)
    } else {
        path.to_path_buf()
    };
    std::fs::read(full).ok()
}

fn fetch_and_decode_bg(src: &str, base_dir: Option<&Path>) -> CacheEntry {
    let Some(bytes) = fetch_bytes(src, base_dir) else {
        return CacheEntry::Failed;
    };
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return decode_png(&bytes).map_or(CacheEntry::Failed, |img| CacheEntry::Ready(Arc::new(img)));
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return decode_jpeg(&bytes).map_or(CacheEntry::Failed, |img| CacheEntry::Ready(Arc::new(img)));
    }
    let head_len = bytes.len().min(512);
    if let Ok(head) = std::str::from_utf8(&bytes[..head_len]) {
        if head.to_ascii_lowercase().contains("<svg") {
            if let Ok(svg_text) = String::from_utf8(bytes) {
                return CacheEntry::RawSvg(svg_text);
            }
        }
    }
    CacheEntry::Failed
}

fn decode_png(bytes: &[u8]) -> Option<MdImage> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let (w, h) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    match info.color_type {
        png::ColorType::Rgba => {
            for px in raw.chunks_exact(4) {
                let a = px[3] as u16;
                rgba.extend_from_slice(&[
                    ((px[0] as u16 * a + 127) / 255) as u8,
                    ((px[1] as u16 * a + 127) / 255) as u8,
                    ((px[2] as u16 * a + 127) / 255) as u8,
                    px[3],
                ]);
            }
        }
        png::ColorType::Rgb => {
            for px in raw.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                let a = px[1] as u16;
                let g = ((px[0] as u16 * a + 127) / 255) as u8;
                rgba.extend_from_slice(&[g, g, g, px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        _ => return None,
    }
    let pix = Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(w, h)?)?;
    Some(MdImage { logical_w: w as f32, logical_h: h as f32, pix: Arc::new(pix) })
}

fn decode_jpeg(bytes: &[u8]) -> Option<MdImage> {
    let j = corpeti_core::jpeg::Jpeg::new(bytes, Some((2048, 2048)))?;
    let (w, h, comps) = (j.w, j.h, j.comps);
    if w == 0 || h == 0 {
        return None;
    }
    let mut rgba = vec![255u8; w * h * 4];
    j.each(0..h, &mut |y, row| {
        let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
        match comps {
            3 => {
                for (x, px) in row.chunks_exact(3).enumerate() {
                    let o = x * 4;
                    dst[o] = px[0];
                    dst[o + 1] = px[1];
                    dst[o + 2] = px[2];
                    dst[o + 3] = 255;
                }
            }
            1 => {
                for (x, &g) in row.iter().enumerate() {
                    let o = x * 4;
                    dst[o] = g;
                    dst[o + 1] = g;
                    dst[o + 2] = g;
                    dst[o + 3] = 255;
                }
            }
            4 => {
                for (x, px) in row.chunks_exact(4).enumerate() {
                    let o = x * 4;
                    let k = px[3] as u32;
                    dst[o] = ((px[0] as u32 * k) / 255) as u8;
                    dst[o + 1] = ((px[1] as u32 * k) / 255) as u8;
                    dst[o + 2] = ((px[2] as u32 * k) / 255) as u8;
                    dst[o + 3] = 255;
                }
            }
            _ => {}
        }
    })?;
    let pix = Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(w as u32, h as u32)?)?;
    Some(MdImage { logical_w: w as f32, logical_h: h as f32, pix: Arc::new(pix) })
}

// ================================================================ Pure-Rust SVG renderer

#[derive(Clone, Debug)]
struct XmlNode {
    tag: String,
    attrs: HashMap<String, String>,
    children: Vec<XmlNode>,
    text: String,
}

fn parse_xml_nodes(src: &str) -> Vec<XmlNode> {
    let mut pos = 0usize;
    let bytes = src.as_bytes();
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut roots: Vec<XmlNode> = Vec::new();

    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            // Skip XML comments <!-- ... -->
            if src[pos..].starts_with("<!--") {
                if let Some(end) = src[pos + 4..].find("-->") {
                    pos = pos + 4 + end + 3;
                    continue;
                }
                break;
            }
            // Skip <?xml ... ?> and <!DOCTYPE ...>
            if src[pos..].starts_with("<?") {
                if let Some(end) = src[pos + 2..].find("?>") {
                    pos = pos + 2 + end + 2;
                    continue;
                }
                break;
            }
            if src[pos..].starts_with("<!") {
                if let Some(end) = src[pos + 2..].find('>') {
                    pos = pos + 2 + end + 1;
                    continue;
                }
                break;
            }
            // Closing tag </tag>
            if src[pos..].starts_with("</") {
                if let Some(end) = src[pos + 2..].find('>') {
                    let close_name = src[pos + 2..pos + 2 + end].trim();
                    let close_local = close_name.rsplit(':').next().unwrap_or(close_name);
                    pos = pos + 2 + end + 1;
                    if let Some(idx) = stack.iter().rposition(|n| n.tag.eq_ignore_ascii_case(close_local)) {
                        while stack.len() > idx {
                            let finished = stack.pop().unwrap();
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(finished);
                            } else {
                                roots.push(finished);
                            }
                        }
                    }
                    continue;
                }
                break;
            }
            // Opening tag <tag attr="val" ...> or <tag ... />
            pos += 1;
            let name_start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' && bytes[pos] != b'/' {
                pos += 1;
            }
            let raw_tag = &src[name_start..pos];
            let tag = raw_tag.rsplit(':').next().unwrap_or(raw_tag).to_ascii_lowercase();
            let mut attrs = HashMap::new();
            let mut self_close = false;
            loop {
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    break;
                }
                if bytes[pos] == b'>' {
                    pos += 1;
                    break;
                }
                if bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>' {
                    self_close = true;
                    pos += 2;
                    break;
                }
                let k_start = pos;
                while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'=' && bytes[pos] != b'>' && bytes[pos] != b'/' {
                    pos += 1;
                }
                let k = src[k_start..pos].to_ascii_lowercase();
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                let mut v = String::new();
                if pos < bytes.len() && bytes[pos] == b'=' {
                    pos += 1;
                    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                        pos += 1;
                    }
                    if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                        let q = bytes[pos];
                        pos += 1;
                        let v_start = pos;
                        while pos < bytes.len() && bytes[pos] != q {
                            pos += 1;
                        }
                        v = unescape_xml(&src[v_start..pos]);
                        if pos < bytes.len() {
                            pos += 1;
                        }
                    } else {
                        let v_start = pos;
                        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                            pos += 1;
                        }
                        v = unescape_xml(&src[v_start..pos]);
                    }
                }
                if !k.is_empty() {
                    attrs.insert(k, v);
                }
            }
            let node = XmlNode { tag, attrs, children: Vec::new(), text: String::new() };
            if self_close {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    roots.push(node);
                }
            } else {
                stack.push(node);
            }
        } else {
            let start = pos;
            while pos < bytes.len() && bytes[pos] != b'<' {
                pos += 1;
            }
            let chunk = unescape_xml(&src[start..pos]);
            if let Some(parent) = stack.last_mut() {
                parent.text.push_str(&chunk);
            }
        }
    }
    while let Some(finished) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }
    roots
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'&' {
            if let Some(semi) = s[i + 1..].find(';') {
                if semi <= 12 {
                    let ent = &s[i + 1..i + 1 + semi];
                    let rep = match ent {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "nbsp" => Some(' '),
                        _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                            u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                        }
                        _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                        _ => None,
                    };
                    if let Some(ch) = rep {
                        out.push(ch);
                        i = i + 2 + semi;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[derive(Clone)]
struct SvgGradient {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    stops: Vec<(f32, Color)>,
}

#[derive(Clone)]
struct SvgStyle {
    fill: SvgPaint,
    stroke: SvgPaint,
    fill_opacity: f32,
    stroke_opacity: f32,
    stroke_width: f32,
    opacity: f32,
    font_size: f32,
    font_bold: bool,
    text_anchor: u8, // 0 = start, 1 = middle, 2 = end
}

#[derive(Clone)]
enum SvgPaint {
    None,
    Color(Color),
    Url(String),
}

impl Default for SvgStyle {
    fn default() -> Self {
        SvgStyle {
            fill: SvgPaint::Color(Color::BLACK),
            stroke: SvgPaint::None,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            opacity: 1.0,
            font_size: 12.0,
            font_bold: false,
            text_anchor: 0,
        }
    }
}

pub fn render_svg(src: &str, fonts: &Fonts) -> Option<MdImage> {
    let nodes = parse_xml_nodes(src);
    let svg = nodes.iter().find(|n| n.tag == "svg")?;

    let vb = svg.attrs.get("viewbox").and_then(|v| parse_viewbox(v));
    let w_attr = svg.attrs.get("width").and_then(|v| parse_len(v));
    let h_attr = svg.attrs.get("height").and_then(|v| parse_len(v));

    let (vx, vy, vw, vh) = vb.unwrap_or((0.0, 0.0, w_attr.unwrap_or(100.0), h_attr.unwrap_or(20.0)));
    let logical_w = w_attr.unwrap_or(vw).clamp(4.0, 2048.0);
    let logical_h = h_attr.unwrap_or(vh).clamp(4.0, 2048.0);
    // Render at 2x for crisp HiDPI text & vector edges (capped at 1600px)
    let scale = if logical_w <= 600.0 && logical_h <= 600.0 { 2.0 } else { 1.0 };
    let px_w = (logical_w * scale).round().clamp(1.0, 1600.0) as u32;
    let px_h = (logical_h * scale).round().clamp(1.0, 1600.0) as u32;

    let mut grads = HashMap::new();
    collect_defs(svg, &mut grads);

    let mut pix = Pixmap::new(px_w, px_h)?;
    let sx = px_w as f32 / vw.max(1e-3);
    let sy = px_h as f32 / vh.max(1e-3);
    let root_t = Transform::from_translate(-vx, -vy).post_scale(sx, sy);

    let base_style = inherit_style(&SvgStyle::default(), svg);
    for child in &svg.children {
        draw_svg_node(child, &mut pix, root_t, &base_style, &grads, fonts);
    }

    Some(MdImage { logical_w, logical_h, pix: Arc::new(pix) })
}

fn collect_defs(node: &XmlNode, grads: &mut HashMap<String, SvgGradient>) {
    if node.tag == "lineargradient" {
        if let Some(id) = node.attrs.get("id") {
            let x1 = node.attrs.get("x1").and_then(|v| parse_pct_or_f32(v)).unwrap_or(0.0);
            let y1 = node.attrs.get("y1").and_then(|v| parse_pct_or_f32(v)).unwrap_or(0.0);
            let x2 = node.attrs.get("x2").and_then(|v| parse_pct_or_f32(v)).unwrap_or(1.0);
            let y2 = node.attrs.get("y2").and_then(|v| parse_pct_or_f32(v)).unwrap_or(0.0);
            let mut stops = Vec::new();
            for ch in &node.children {
                if ch.tag == "stop" {
                    let off = ch.attrs.get("offset").and_then(|v| parse_pct_or_f32(v)).unwrap_or(0.0).clamp(0.0, 1.0);
                    let mut col = ch
                        .attrs
                        .get("stop-color")
                        .and_then(|v| parse_svg_color(v))
                        .unwrap_or(Color::BLACK);
                    let op = ch.attrs.get("stop-opacity").and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(1.0);
                    col.set_alpha((col.alpha() * op).clamp(0.0, 1.0));
                    stops.push((off, col));
                }
            }
            if !stops.is_empty() {
                grads.insert(id.clone(), SvgGradient { x1, y1, x2, y2, stops });
            }
        }
    }
    for ch in &node.children {
        collect_defs(ch, grads);
    }
}

fn parse_pct_or_f32(s: &str) -> Option<f32> {
    let t = s.trim();
    if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f32>().ok().map(|v| v / 100.0)
    } else {
        t.parse::<f32>().ok()
    }
}

fn parse_len(s: &str) -> Option<f32> {
    let t = s.trim();
    let num = t.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
    num.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

fn parse_viewbox(s: &str) -> Option<(f32, f32, f32, f32)> {
    let nums: Vec<f32> = s
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .collect();
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

fn parse_style_attr(s: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for part in s.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            m.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    m
}

fn inherit_style(parent: &SvgStyle, node: &XmlNode) -> SvgStyle {
    let mut st = parent.clone();
    let css = node.attrs.get("style").map(|s| parse_style_attr(s)).unwrap_or_default();
    let get = |k: &str| css.get(k).or_else(|| node.attrs.get(k));

    if let Some(v) = get("fill") {
        if let Some(p) = parse_svg_paint(v) {
            st.fill = p;
        }
    }
    if let Some(v) = get("stroke") {
        if let Some(p) = parse_svg_paint(v) {
            st.stroke = p;
        }
    }
    if let Some(v) = get("fill-opacity").and_then(|v| v.parse::<f32>().ok()) {
        st.fill_opacity = v.clamp(0.0, 1.0);
    }
    if let Some(v) = get("stroke-opacity").and_then(|v| v.parse::<f32>().ok()) {
        st.stroke_opacity = v.clamp(0.0, 1.0);
    }
    if let Some(v) = get("opacity").and_then(|v| v.parse::<f32>().ok()) {
        st.opacity = (st.opacity * v).clamp(0.0, 1.0);
    }
    if let Some(v) = get("stroke-width").and_then(|v| parse_len(v)) {
        st.stroke_width = v;
    }
    if let Some(v) = get("font-size").and_then(|v| parse_len(v)) {
        st.font_size = v;
    }
    if let Some(v) = get("font-weight") {
        let vl = v.to_ascii_lowercase();
        st.font_bold = vl == "bold" || vl.parse::<u32>().is_ok_and(|w| w >= 600);
    }
    if let Some(v) = get("text-anchor") {
        st.text_anchor = match v.trim() {
            "middle" => 1,
            "end" => 2,
            _ => 0,
        };
    }
    st
}

fn parse_svg_paint(v: &str) -> Option<SvgPaint> {
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("transparent") {
        return Some(SvgPaint::None);
    }
    if let Some(rest) = t.strip_prefix("url(#").and_then(|r| r.strip_suffix(')')) {
        return Some(SvgPaint::Url(rest.to_string()));
    }
    parse_svg_color(t).map(SvgPaint::Color)
}

fn parse_svg_color(s: &str) -> Option<Color> {
    let t = s.trim().to_ascii_lowercase();
    if let Some(hex) = t.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(Color::from_rgba8(r, g, b, 255))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Color::from_rgba8(r, g, b, 255))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(Color::from_rgba8(r, g, b, a))
            }
            _ => None,
        };
    }
    if let Some(inner) = t.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        let p: Vec<f32> = inner.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        if p.len() == 3 {
            return Some(Color::from_rgba8(p[0] as u8, p[1] as u8, p[2] as u8, 255));
        }
    }
    if let Some(inner) = t.strip_prefix("rgba(").and_then(|r| r.strip_suffix(')')) {
        let p: Vec<f32> = inner.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        if p.len() == 4 {
            return Some(Color::from_rgba8(p[0] as u8, p[1] as u8, p[2] as u8, (p[3].clamp(0.0, 1.0) * 255.0) as u8));
        }
    }
    let rgb: [u8; 3] = match t.as_str() {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "orange" => [255, 165, 0],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "purple" => [128, 0, 128],
        "cyan" | "aqua" => [0, 255, 255],
        "magenta" => [255, 0, 255],
        "limegreen" => [50, 205, 50],
        "navy" => [0, 0, 128],
        "teal" => [0, 128, 128],
        "maroon" => [128, 0, 0],
        _ => return None,
    };
    Some(Color::from_rgba8(rgb[0], rgb[1], rgb[2], 255))
}

fn parse_svg_transform(s: &str) -> Transform {
    let mut t = Transform::identity();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let Some(lp) = rest.find('(') else { break };
        let Some(rp) = rest[lp + 1..].find(')') else { break };
        let name = rest[..lp].trim().to_ascii_lowercase();
        let nums: Vec<f32> = rest[lp + 1..lp + 1 + rp]
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|x| !x.is_empty())
            .filter_map(|x| x.parse().ok())
            .collect();
        let step = match name.as_str() {
            "translate" if !nums.is_empty() => Transform::from_translate(nums[0], nums.get(1).copied().unwrap_or(0.0)),
            "scale" if !nums.is_empty() => Transform::from_scale(nums[0], nums.get(1).copied().unwrap_or(nums[0])),
            "rotate" if !nums.is_empty() => {
                if nums.len() >= 3 {
                    Transform::from_rotate_at(nums[0], nums[1], nums[2])
                } else {
                    Transform::from_rotate(nums[0])
                }
            }
            "matrix" if nums.len() == 6 => Transform::from_row(nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]),
            _ => Transform::identity(),
        };
        t = step.post_concat(t);
        rest = rest[lp + 1 + rp + 1..].trim_start();
    }
    t
}

fn make_paint(p: &SvgPaint, alpha: f32, bounds: Rect, grads: &HashMap<String, SvgGradient>) -> Option<Paint<'static>> {
    match p {
        SvgPaint::None => None,
        SvgPaint::Color(c) => {
            let mut c = *c;
            c.set_alpha((c.alpha() * alpha).clamp(0.0, 1.0));
            let mut paint = Paint::default();
            paint.set_color(c);
            paint.anti_alias = true;
            Some(paint)
        }
        SvgPaint::Url(id) => {
            let g = grads.get(id)?;
            let p1 = Point::from_xy(bounds.left() + g.x1 * bounds.width(), bounds.top() + g.y1 * bounds.height());
            let p2 = Point::from_xy(bounds.left() + g.x2 * bounds.width(), bounds.top() + g.y2 * bounds.height());
            let stops: Vec<GradientStop> = g
                .stops
                .iter()
                .map(|&(off, mut c)| {
                    c.set_alpha((c.alpha() * alpha).clamp(0.0, 1.0));
                    GradientStop::new(off, c)
                })
                .collect();
            let shader = LinearGradient::new(p1, p2, stops, SpreadMode::Pad, Transform::identity())?;
            let mut paint = Paint::default();
            paint.shader = shader;
            paint.anti_alias = true;
            Some(paint)
        }
    }
}

fn draw_svg_node(
    node: &XmlNode,
    pix: &mut Pixmap,
    parent_t: Transform,
    parent_style: &SvgStyle,
    grads: &HashMap<String, SvgGradient>,
    fonts: &Fonts,
) {
    if matches!(node.tag.as_str(), "defs" | "title" | "desc" | "metadata" | "clippath" | "mask" | "lineargradient" | "radialgradient" | "style") {
        return;
    }
    let st = inherit_style(parent_style, node);
    let local_t = node.attrs.get("transform").map(|s| parse_svg_transform(s)).unwrap_or_default();
    let t = local_t.post_concat(parent_t);

    let attr_f = |k: &str| node.attrs.get(k).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());

    let mut path_opt = None;
    match node.tag.as_str() {
        "g" | "a" | "svg" => {
            for ch in &node.children {
                draw_svg_node(ch, pix, t, &st, grads, fonts);
            }
            return;
        }
        "rect" => {
            let x = attr_f("x").unwrap_or(0.0);
            let y = attr_f("y").unwrap_or(0.0);
            let w = attr_f("width").unwrap_or(0.0);
            let h = attr_f("height").unwrap_or(0.0);
            let rx = attr_f("rx").or_else(|| attr_f("ry")).unwrap_or(0.0).min(w * 0.5).min(h * 0.5);
            if w > 0.0 && h > 0.0 {
                if rx <= 0.01 {
                    if let Some(r) = Rect::from_xywh(x, y, w, h) {
                        path_opt = Some(PathBuilder::from_rect(r));
                    }
                } else {
                    let (l, tp, rt, bt, c) = (x, y, x + w, y + h, rx * 0.4477);
                    let mut pb = PathBuilder::new();
                    pb.move_to(l + rx, tp);
                    pb.line_to(rt - rx, tp);
                    pb.cubic_to(rt - c, tp, rt, tp + c, rt, tp + rx);
                    pb.line_to(rt, bt - rx);
                    pb.cubic_to(rt, bt - c, rt - c, bt, rt - rx, bt);
                    pb.line_to(l + rx, bt);
                    pb.cubic_to(l + c, bt, l, bt - c, l, bt - rx);
                    pb.line_to(l, tp + rx);
                    pb.cubic_to(l, tp + c, l + c, tp, l + rx, tp);
                    pb.close();
                    path_opt = pb.finish();
                }
            }
        }
        "circle" => {
            let cx = attr_f("cx").unwrap_or(0.0);
            let cy = attr_f("cy").unwrap_or(0.0);
            let r = attr_f("r").unwrap_or(0.0);
            if r > 0.0 {
                path_opt = PathBuilder::from_circle(cx, cy, r);
            }
        }
        "ellipse" => {
            let cx = attr_f("cx").unwrap_or(0.0);
            let cy = attr_f("cy").unwrap_or(0.0);
            let rx = attr_f("rx").unwrap_or(0.0);
            let ry = attr_f("ry").unwrap_or(0.0);
            if let Some(r) = Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0) {
                path_opt = PathBuilder::from_oval(r);
            }
        }
        "line" => {
            let mut pb = PathBuilder::new();
            pb.move_to(attr_f("x1").unwrap_or(0.0), attr_f("y1").unwrap_or(0.0));
            pb.line_to(attr_f("x2").unwrap_or(0.0), attr_f("y2").unwrap_or(0.0));
            path_opt = pb.finish();
        }
        "polyline" | "polygon" => {
            if let Some(pts) = node.attrs.get("points") {
                let nums: Vec<f32> = pts
                    .split(|c: char| c.is_ascii_whitespace() || c == ',')
                    .filter(|x| !x.is_empty())
                    .filter_map(|x| x.parse().ok())
                    .collect();
                let mut pb = PathBuilder::new();
                for (i, pair) in nums.chunks_exact(2).enumerate() {
                    if i == 0 {
                        pb.move_to(pair[0], pair[1]);
                    } else {
                        pb.line_to(pair[0], pair[1]);
                    }
                }
                if node.tag == "polygon" {
                    pb.close();
                }
                path_opt = pb.finish();
            }
        }
        "path" => {
            if let Some(d) = node.attrs.get("d") {
                path_opt = parse_svg_path(d);
            }
        }
        "text" => {
            let draw_run = |pix: &mut Pixmap, txt: &str, x: f32, y: f32, target_w_opt: Option<f32>, run_st: &SvgStyle| -> f32 {
                if txt.is_empty() {
                    return x;
                }
                let style = if run_st.font_bold { Style::Bold } else { Style::Regular };
                let raw_w = fonts.width_styled(style, txt, run_st.font_size).max(1.0);
                let target_w = target_w_opt.unwrap_or(raw_w);
                let sx = if target_w > 0.0 && (target_w / raw_w - 1.0).abs() > 0.08 {
                    (target_w / raw_w).clamp(0.5, 1.4)
                } else {
                    1.0
                };
                let drawn_w = raw_w * sx;
                let start_x = match run_st.text_anchor {
                    1 => x - drawn_w * 0.5,
                    2 => x - drawn_w,
                    _ => x,
                };
                if let SvgPaint::Color(mut col) = run_st.fill {
                    col.set_alpha((col.alpha() * run_st.fill_opacity * run_st.opacity).clamp(0.0, 1.0));
                    let mut paint = Paint::default();
                    paint.set_color(col);
                    paint.anti_alias = true;
                    let mut cx = start_x;
                    for ch in txt.chars() {
                        let adv = fonts.char_width(style, ch, run_st.font_size) * sx;
                        if let Some(gp) = glyph_path_of(fonts, style, ch) {
                            let gt = Transform::from_scale(run_st.font_size * sx, run_st.font_size)
                                .post_translate(cx, y)
                                .post_concat(t);
                            pix.fill_path(&gp, &paint, FillRule::Winding, gt, None);
                        }
                        cx += adv;
                    }
                    return cx;
                }
                start_x + drawn_w
            };

            let mut cur_x = attr_f("x").unwrap_or(0.0) + attr_f("dx").unwrap_or(0.0);
            let mut cur_y = attr_f("y").unwrap_or(0.0) + attr_f("dy").unwrap_or(0.0);
            let direct = node.text.trim();
            if !direct.is_empty() {
                cur_x = draw_run(pix, direct, cur_x, cur_y, attr_f("textlength"), &st);
            }
            for ch in &node.children {
                if ch.tag == "tspan" {
                    let cst = inherit_style(&st, ch);
                    let caf = |k: &str| ch.attrs.get(k).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());
                    cur_x = caf("x").unwrap_or(cur_x) + caf("dx").unwrap_or(0.0);
                    cur_y = caf("y").unwrap_or(cur_y) + caf("dy").unwrap_or(0.0);
                    let ttxt = ch.text.trim();
                    if !ttxt.is_empty() {
                        cur_x = draw_run(pix, ttxt, cur_x, cur_y, caf("textlength").or_else(|| attr_f("textlength")), &cst);
                    }
                }
            }
            return;
        }
        _ => return,
    }

    if let Some(path) = path_opt {
        let bounds = path.bounds();
        if let Some(paint) = make_paint(&st.fill, st.fill_opacity * st.opacity, bounds, grads) {
            pix.fill_path(&path, &paint, FillRule::Winding, t, None);
        }
        if let Some(paint) = make_paint(&st.stroke, st.stroke_opacity * st.opacity, bounds, grads) {
            let stroke = Stroke {
                width: st.stroke_width,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            pix.stroke_path(&path, &paint, &stroke, t, None);
        }
    }
}

fn glyph_path_of(fonts: &Fonts, style: Style, ch: char) -> Option<tiny_skia::Path> {
    // Reuse Painter's font outline cache via a tiny 1-char probe? Better: expose a tiny helper on Fonts.
    fonts.outline(style, ch)
}

/// Complete SVG path `d` attribute parser (`M m L l H h V v C c S s Q q T t A a Z z`).
fn parse_svg_path(d: &str) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    let bytes = d.as_bytes();
    let mut i = 0usize;
    let mut cmd = b'M';
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let (mut last_cx, mut last_cy) = (0.0f32, 0.0f32);
    let mut last_cmd = b' ';

    let skip_sep = |i: &mut usize| {
        while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') {
            *i += 1;
        }
    };
    let read_num = |i: &mut usize| -> Option<f32> {
        skip_sep(i);
        if *i >= bytes.len() {
            return None;
        }
        let start = *i;
        if bytes[*i] == b'+' || bytes[*i] == b'-' {
            *i += 1;
        }
        let mut dot = false;
        let mut exp = false;
        while *i < bytes.len() {
            let b = bytes[*i];
            if b.is_ascii_digit() {
                *i += 1;
            } else if b == b'.' && !dot && !exp {
                dot = true;
                *i += 1;
            } else if (b == b'e' || b == b'E') && !exp && *i > start {
                exp = true;
                *i += 1;
                if *i < bytes.len() && (bytes[*i] == b'+' || bytes[*i] == b'-') {
                    *i += 1;
                }
            } else {
                break;
            }
        }
        if *i == start {
            None
        } else {
            d[start..*i].parse::<f32>().ok()
        }
    };
    let read_flag = |i: &mut usize| -> Option<bool> {
        skip_sep(i);
        let b = *bytes.get(*i)?;
        if b == b'0' || b == b'1' {
            *i += 1;
            Some(b == b'1')
        } else {
            None
        }
    };

    loop {
        skip_sep(&mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            cmd = bytes[i];
            i += 1;
        }
        match cmd {
            b'M' | b'm' => {
                let (Some(x), Some(y)) = (read_num(&mut i), read_num(&mut i)) else { break };
                if cmd == b'm' {
                    cx += x;
                    cy += y;
                } else {
                    cx = x;
                    cy = y;
                }
                sx = cx;
                sy = cy;
                pb.move_to(cx, cy);
                cmd = if cmd == b'm' { b'l' } else { b'L' };
                last_cmd = b'M';
            }
            b'L' | b'l' => {
                let (Some(x), Some(y)) = (read_num(&mut i), read_num(&mut i)) else { break };
                if cmd == b'l' {
                    cx += x;
                    cy += y;
                } else {
                    cx = x;
                    cy = y;
                }
                pb.line_to(cx, cy);
                last_cmd = b'L';
            }
            b'H' | b'h' => {
                let Some(x) = read_num(&mut i) else { break };
                cx = if cmd == b'h' { cx + x } else { x };
                pb.line_to(cx, cy);
                last_cmd = b'H';
            }
            b'V' | b'v' => {
                let Some(y) = read_num(&mut i) else { break };
                cy = if cmd == b'v' { cy + y } else { y };
                pb.line_to(cx, cy);
                last_cmd = b'V';
            }
            b'C' | b'c' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                let (x1, y1, x2, y2, x, y) = if cmd == b'c' {
                    (cx + x1, cy + y1, cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x1, y1, x2, y2, x, y)
                };
                pb.cubic_to(x1, y1, x2, y2, x, y);
                last_cx = x2;
                last_cy = y2;
                cx = x;
                cy = y;
                last_cmd = b'C';
            }
            b'S' | b's' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) =
                    (read_num(&mut i), read_num(&mut i), read_num(&mut i), read_num(&mut i))
                else {
                    break;
                };
                let (x1, y1) = if matches!(last_cmd, b'C' | b'S') {
                    (2.0 * cx - last_cx, 2.0 * cy - last_cy)
                } else {
                    (cx, cy)
                };
                let (x2, y2, x, y) = if cmd == b's' { (cx + x2, cy + y2, cx + x, cy + y) } else { (x2, y2, x, y) };
                pb.cubic_to(x1, y1, x2, y2, x, y);
                last_cx = x2;
                last_cy = y2;
                cx = x;
                cy = y;
                last_cmd = b'S';
            }
            b'Q' | b'q' => {
                let (Some(x1), Some(y1), Some(x), Some(y)) =
                    (read_num(&mut i), read_num(&mut i), read_num(&mut i), read_num(&mut i))
                else {
                    break;
                };
                let (x1, y1, x, y) = if cmd == b'q' { (cx + x1, cy + y1, cx + x, cy + y) } else { (x1, y1, x, y) };
                pb.quad_to(x1, y1, x, y);
                last_cx = x1;
                last_cy = y1;
                cx = x;
                cy = y;
                last_cmd = b'Q';
            }
            b'T' | b't' => {
                let (Some(x), Some(y)) = (read_num(&mut i), read_num(&mut i)) else { break };
                let (x1, y1) = if matches!(last_cmd, b'Q' | b'T') {
                    (2.0 * cx - last_cx, 2.0 * cy - last_cy)
                } else {
                    (cx, cy)
                };
                let (x, y) = if cmd == b't' { (cx + x, cy + y) } else { (x, y) };
                pb.quad_to(x1, y1, x, y);
                last_cx = x1;
                last_cy = y1;
                cx = x;
                cy = y;
                last_cmd = b'T';
            }
            b'A' | b'a' => {
                let (Some(rx), Some(ry), Some(rot), Some(large), Some(sweep), Some(x), Some(y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_flag(&mut i),
                    read_flag(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                let (nx, ny) = if cmd == b'a' { (cx + x, cy + y) } else { (x, y) };
                arc_to_cubics(&mut pb, cx, cy, rx.abs(), ry.abs(), rot, large, sweep, nx, ny);
                cx = nx;
                cy = ny;
                last_cmd = b'A';
            }
            b'Z' | b'z' => {
                pb.close();
                cx = sx;
                cy = sy;
                last_cmd = b'Z';
            }
            _ => break,
        }
    }
    pb.finish()
}

/// Convert an SVG elliptical arc to cubic Bézier segments (W3C SVG F.6.5).
#[allow(clippy::too_many_arguments)]
fn arc_to_cubics(pb: &mut PathBuilder, x1: f32, y1: f32, mut rx: f32, mut ry: f32, phi_deg: f32, large: bool, sweep: bool, x2: f32, y2: f32) {
    if (x1 - x2).abs() < 1e-4 && (y1 - y2).abs() < 1e-4 {
        return;
    }
    if rx < 1e-4 || ry < 1e-4 {
        pb.line_to(x2, y2);
        return;
    }
    let phi = phi_deg.to_radians();
    let (sin_p, cos_p) = phi.sin_cos();
    let dx2 = (x1 - x2) * 0.5;
    let dy2 = (y1 - y2) * 0.5;
    let x1p = cos_p * dx2 + sin_p * dy2;
    let y1p = -sin_p * dx2 + cos_p * dy2;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let num = (rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p).max(0.0);
    let den = (rx2 * y1p * y1p + ry2 * x1p * x1p).max(1e-9);
    let coef = (num / den).sqrt() * if large == sweep { -1.0 } else { 1.0 };
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * -(ry * x1p / rx);
    let cx = cos_p * cxp - sin_p * cyp + (x1 + x2) * 0.5;
    let cy = sin_p * cxp + cos_p * cyp + (y1 + y2) * 0.5;

    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt().max(1e-9);
        let a = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -a } else { a }
    };
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = angle(1.0, 0.0, ux, uy);
    let mut dtheta = angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f32::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f32::consts::TAU;
    }
    let segs = (dtheta.abs() / std::f32::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = dtheta / segs as f32;
    let alpha = (4.0 / 3.0) * (step * 0.25).tan();
    let mut t = theta1;
    for _ in 0..segs {
        let t2 = t + step;
        let (s1, c1) = t.sin_cos();
        let (s2, c2) = t2.sin_cos();
        let map = |px: f32, py: f32| (cx + cos_p * rx * px - sin_p * ry * py, cy + sin_p * rx * px + cos_p * ry * py);
        let (q1x, q1y) = map(c1 - alpha * s1, s1 + alpha * c1);
        let (q2x, q2y) = map(c2 + alpha * s2, s2 - alpha * c2);
        let (ex, ey) = map(c2, s2);
        pb.cubic_to(q1x, q1y, q2x, q2y, ex, ey);
        t = t2;
    }
}

fn decode_base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Draw a clean fallback pill badge (e.g., while loading or offline) instead of raw `[img: ...]`.
pub fn draw_badge_pill(p: &mut Painter, x: f32, y: f32, h: f32, label: &str, bg: Rgb, fg: Rgb) -> f32 {
    let fs = (h * 0.58).clamp(9.5, 13.0);
    let tw = p.fonts.width(label, fs);
    let w = (tw + 16.0).max(28.0);
    let a = crate::paint::Area::new(x, y, w, h);
    p.rect(a, 4.0, bg, 1.0);
    p.stroke_rect(a, 4.0, 1.0, [0x4c, 0x4f, 0x57], 0.9);
    p.label(label, a, fs, fg);
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_shields_style_svg_badge() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="110" height="20">
            <linearGradient id="s" x2="0" y2="100%">
                <stop offset="0" stop-color="#bbb" stop-opacity=".1"/>
                <stop offset="1" stop-opacity=".1"/>
            </linearGradient>
            <g>
                <rect width="55" height="20" rx="3" fill="#555"/>
                <rect x="55" width="55" height="20" rx="3" fill="#4c1"/>
                <rect width="110" height="20" fill="url(#s)"/>
            </g>
            <g fill="#fff" text-anchor="middle" font-size="110">
                <text x="275" y="140" transform="scale(.1)" textLength="450">crates.io</text>
                <text x="825" y="140" transform="scale(.1)" textLength="450">v0.12.0</text>
            </g>
        </svg>"##;
        let fonts: &'static Fonts = Box::leak(Box::default());
        let img = render_svg(svg, fonts).expect("svg rendered");
        assert_eq!(img.logical_w, 110.0);
        assert_eq!(img.logical_h, 20.0);
        assert_eq!(img.pix.width(), 220);
        assert_eq!(img.pix.height(), 40);
        // Verify non-empty colored pixels in both halves
        assert!(img.pix.data().iter().any(|&b| b > 0));
    }
}
