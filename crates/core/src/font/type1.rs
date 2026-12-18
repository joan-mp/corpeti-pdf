//! Type 1 fonts (FontFile): eexec decryption and the charstring interpreter.

use crate::font::encodings;
use std::collections::HashMap;
use tiny_skia::PathBuilder;

pub struct Type1Font {
    pub matrix: [f64; 6],
    pub encoding: Vec<Option<String>>,
    pub glyphs: HashMap<String, Vec<u8>>,
    pub subrs: Vec<Vec<u8>>,
}

fn decrypt(data: &[u8], mut r: u16, skip: usize) -> Vec<u8> {
    const C1: u16 = 52845;
    const C2: u16 = 22719;
    let mut out = Vec::with_capacity(data.len());
    for &c in data {
        out.push(c ^ (r >> 8) as u8);
        r = (c as u16).wrapping_add(r).wrapping_mul(C1).wrapping_add(C2);
    }
    if out.len() >= skip {
        out.drain(..skip);
    } else {
        out.clear();
    }
    out
}

/// Remove PFB segment headers if present.
fn strip_pfb(d: &[u8]) -> Vec<u8> {
    if d.first() != Some(&0x80) {
        return d.to_vec();
    }
    let mut out = Vec::with_capacity(d.len());
    let mut i = 0;
    while i + 6 <= d.len() && d[i] == 0x80 {
        let t = d[i + 1];
        if t == 3 {
            break;
        }
        let n = u32::from_le_bytes([d[i + 2], d[i + 3], d[i + 4], d[i + 5]]) as usize;
        let s = i + 6;
        let e = (s + n).min(d.len());
        out.extend_from_slice(&d[s..e]);
        i = e;
    }
    out
}

fn is_hex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

fn tokens(s: &[u8], mut f: impl FnMut(&[u8], usize) -> bool) {
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'%' {
            while i < s.len() && s[i] != b'\n' && s[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        let st = i;
        if matches!(c, b'[' | b']' | b'{' | b'}') {
            i += 1;
        } else {
            if c == b'/' {
                i += 1;
            }
            while i < s.len() && !s[i].is_ascii_whitespace() && !matches!(s[i], b'[' | b']' | b'{' | b'}' | b'/' | b'(' | b')') {
                i += 1;
            }
        }
        if i == st {
            i += 1;
            continue;
        }
        if !f(&s[st..i], i) {
            return;
        }
    }
}

fn parse_int(t: &[u8]) -> Option<i64> {
    std::str::from_utf8(t).ok()?.parse().ok()
}

impl Type1Font {
    pub fn parse(raw: &[u8]) -> Option<Type1Font> {
        let data = strip_pfb(raw);
        let ee = crate::parse::find(&data, b"eexec", 0)?;
        let clear = &data[..ee];
        let mut bin_start = ee + 5;
        while bin_start < data.len() && data[bin_start].is_ascii_whitespace() {
            bin_start += 1;
        }
        let mut enc = &data[bin_start..];
        let hexed;
        if enc.len() >= 4 && enc[..4].iter().all(|&c| is_hex(c)) {
            hexed = crate::filters::asciihex_decode(enc);
            enc = &hexed;
        }
        let private = decrypt(enc, 55665, 4);

        let mut font = Type1Font {
            matrix: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
            encoding: vec![None; 256],
            glyphs: HashMap::new(),
            subrs: Vec::new(),
        };

        // Cleartext: FontMatrix and Encoding.
        if let Some(p) = crate::parse::find(clear, b"/FontMatrix", 0) {
            let mut nums = Vec::new();
            tokens(&clear[p + 11..], |t, _| {
                if t == b"[" || t == b"{" {
                    return true;
                }
                if t == b"]" || t == b"}" {
                    return false;
                }
                if let Ok(v) = std::str::from_utf8(t).unwrap_or("x").parse::<f64>() {
                    nums.push(v);
                }
                nums.len() < 6
            });
            if nums.len() == 6 {
                font.matrix.copy_from_slice(&nums);
            }
        }
        if let Some(p) = crate::parse::find(clear, b"/Encoding", 0) {
            let rest = &clear[p + 9..];
            let mut standard = false;
            let mut toks: Vec<Vec<u8>> = Vec::new();
            tokens(rest, |t, _| {
                if toks.is_empty() && t == b"StandardEncoding" {
                    standard = true;
                    return false;
                }
                toks.push(t.to_vec());
                t != b"def" && toks.len() < 4000
            });
            if standard {
                for (i, n) in encodings::STANDARD.iter().enumerate() {
                    font.encoding[i] = n.map(|s| s.to_string());
                }
            } else {
                for w in toks.windows(4) {
                    if w[0] == b"dup" && w[3] == b"put" && w[2].first() == Some(&b'/') {
                        if let Some(code) = parse_int(&w[1]) {
                            if (0..256).contains(&code) {
                                font.encoding[code as usize] = Some(String::from_utf8_lossy(&w[2][1..]).into_owned());
                            }
                        }
                    }
                }
            }
        } else {
            for (i, n) in encodings::STANDARD.iter().enumerate() {
                font.encoding[i] = n.map(|s| s.to_string());
            }
        }

        // Private dict: lenIV, Subrs, CharStrings.
        let len_iv = crate::parse::find(&private, b"/lenIV", 0)
            .and_then(|p| {
                let mut v = None;
                tokens(&private[p + 6..], |t, _| {
                    v = parse_int(t);
                    false
                });
                v
            })
            .unwrap_or(4);
        let cs_decrypt = |b: &[u8]| -> Vec<u8> {
            if len_iv < 0 {
                b.to_vec()
            } else {
                decrypt(b, 4330, len_iv as usize)
            }
        };

        // Binary-safe scanner over the private section.
        let p = &private;
        let read_bin = |i: usize, n: usize| -> Option<(Vec<u8>, usize)> {
            // After the RD token there is exactly one space.
            let s = i + 1;
            let e = s.checked_add(n)?;
            if e > p.len() {
                return None;
            }
            Some((p[s..e].to_vec(), e))
        };
        // Subrs.
        if let Some(sp) = crate::parse::find(p, b"/Subrs", 0) {
            let mut i = sp + 6;
            // count
            let mut count = 0usize;
            tokens(&p[i..], |t, e| {
                if let Some(v) = parse_int(t) {
                    count = v.max(0) as usize;
                    i += e;
                    return false;
                }
                true
            });
            font.subrs = vec![Vec::new(); count.min(1 << 16)];
            // Entries: dup idx len RD <bin> NP
            let mut found = 0;
            while found < count && i < p.len() {
                let Some(dp) = crate::parse::find(p, b"dup", i) else { break };
                // Stop at CharStrings.
                if let Some(cs) = crate::parse::find(p, b"/CharStrings", i) {
                    if cs < dp {
                        break;
                    }
                }
                let mut toks: Vec<(Vec<u8>, usize)> = Vec::new();
                tokens(&p[dp..], |t, e| {
                    toks.push((t.to_vec(), dp + e));
                    toks.len() < 4
                });
                if toks.len() < 4 {
                    break;
                }
                let (Some(idx), Some(len)) = (parse_int(&toks[1].0), parse_int(&toks[2].0)) else {
                    i = dp + 3;
                    continue;
                };
                let rd_end = toks[3].1;
                match read_bin(rd_end, len.max(0) as usize) {
                    Some((bin, e)) => {
                        if (idx as usize) < font.subrs.len() {
                            font.subrs[idx as usize] = cs_decrypt(&bin);
                        }
                        i = e;
                        found += 1;
                    }
                    None => break,
                }
            }
        }
        // CharStrings: /name len RD <bin> ND
        if let Some(cp) = crate::parse::find(p, b"/CharStrings", 0) {
            let mut i = cp + 12;
            // Skip "N dict dup begin".
            if let Some(b) = crate::parse::find(p, b"begin", i) {
                i = b + 5;
            }
            loop {
                // Next name token.
                while i < p.len() && p[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= p.len() || p[i] != b'/' {
                    // "end" or garbage: try to find the next '/' that's followed by a length.
                    if p[i..].starts_with(b"end") || i >= p.len() {
                        break;
                    }
                    i += 1;
                    continue;
                }
                let mut toks: Vec<(Vec<u8>, usize)> = Vec::new();
                tokens(&p[i..], |t, e| {
                    toks.push((t.to_vec(), i + e));
                    toks.len() < 3
                });
                if toks.len() < 3 {
                    break;
                }
                let name = String::from_utf8_lossy(&toks[0].0[1..]).into_owned();
                let Some(len) = parse_int(&toks[1].0) else { break };
                match read_bin(toks[2].1, len.max(0) as usize) {
                    Some((bin, e)) => {
                        font.glyphs.insert(name, cs_decrypt(&bin));
                        i = e;
                        // Skip ND / |-
                        while i < p.len() && p[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        while i < p.len() && !p[i].is_ascii_whitespace() && p[i] != b'/' {
                            i += 1;
                        }
                    }
                    None => break,
                }
            }
        }
        if font.glyphs.is_empty() {
            return None;
        }
        Some(font)
    }

    /// Glyph outline in glyph space, and its advance width.
    pub fn outline(&self, name: &str) -> Option<(tiny_skia::Path, f64)> {
        let cs = self.glyphs.get(name)?;
        let mut st = T1State::default();
        let mut pb = PathBuilder::new();
        st.run(self, cs, &mut pb, 0);
        if let Some((asb, adx, ady, bchar, achar)) = st.seac.take() {
            // Base, then accent offset by (adx - asb, ady).
            let base = encodings::STANDARD.get(bchar as usize).copied().flatten();
            let acc = encodings::STANDARD.get(achar as usize).copied().flatten();
            let mut pb = PathBuilder::new();
            let mut width = 0.0;
            if let Some(cs) = base.and_then(|b| self.glyphs.get(b)) {
                let mut s2 = T1State::default();
                s2.run(self, cs, &mut pb, 0);
                width = s2.width;
            }
            if let Some(cs) = acc.and_then(|a| self.glyphs.get(a)) {
                let mut s3 = T1State { offset: (adx - asb, ady), ..Default::default() };
                s3.run(self, cs, &mut pb, 0);
            }
            return Some((pb.finish().unwrap_or_else(empty_path), width));
        }
        Some((pb.finish().unwrap_or_else(empty_path), st.width))
    }
}

pub fn empty_path() -> tiny_skia::Path {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(0.0, 0.0);
    pb.finish().unwrap()
}

#[derive(Default)]
struct T1State {
    stack: Vec<f64>,
    ps: Vec<f64>,
    x: f64,
    y: f64,
    width: f64,
    open: bool,
    flex: Option<Vec<(f64, f64)>>,
    seac: Option<(f64, f64, f64, i64, i64)>,
    offset: (f64, f64),
    done: bool,
}

impl T1State {
    fn mv(&mut self, pb: &mut PathBuilder, dx: f64, dy: f64) {
        self.x += dx;
        self.y += dy;
        if let Some(f) = &mut self.flex {
            f.push((self.x, self.y));
            return;
        }
        if self.open {
            pb.close();
        }
        pb.move_to((self.x + self.offset.0) as f32, (self.y + self.offset.1) as f32);
        self.open = true;
    }
    fn ln(&mut self, pb: &mut PathBuilder, dx: f64, dy: f64) {
        if !self.open {
            pb.move_to((self.x + self.offset.0) as f32, (self.y + self.offset.1) as f32);
            self.open = true;
        }
        self.x += dx;
        self.y += dy;
        pb.line_to((self.x + self.offset.0) as f32, (self.y + self.offset.1) as f32);
    }
    #[allow(clippy::too_many_arguments)]
    fn cv(&mut self, pb: &mut PathBuilder, d1x: f64, d1y: f64, d2x: f64, d2y: f64, d3x: f64, d3y: f64) {
        if !self.open {
            pb.move_to((self.x + self.offset.0) as f32, (self.y + self.offset.1) as f32);
            self.open = true;
        }
        let (x1, y1) = (self.x + d1x, self.y + d1y);
        let (x2, y2) = (x1 + d2x, y1 + d2y);
        let (x3, y3) = (x2 + d3x, y2 + d3y);
        let (ox, oy) = self.offset;
        pb.cubic_to(
            (x1 + ox) as f32,
            (y1 + oy) as f32,
            (x2 + ox) as f32,
            (y2 + oy) as f32,
            (x3 + ox) as f32,
            (y3 + oy) as f32,
        );
        self.x = x3;
        self.y = y3;
    }

    fn run(&mut self, font: &Type1Font, cs: &[u8], pb: &mut PathBuilder, depth: u32) {
        if depth > 10 {
            return;
        }
        let mut i = 0;
        while i < cs.len() && !self.done {
            let v = cs[i];
            i += 1;
            if v >= 32 {
                let n = if v <= 246 {
                    v as i32 - 139
                } else if v <= 250 {
                    let w = *cs.get(i).unwrap_or(&0) as i32;
                    i += 1;
                    (v as i32 - 247) * 256 + w + 108
                } else if v <= 254 {
                    let w = *cs.get(i).unwrap_or(&0) as i32;
                    i += 1;
                    -(v as i32 - 251) * 256 - w - 108
                } else {
                    if i + 4 > cs.len() {
                        return;
                    }
                    let n = i32::from_be_bytes([cs[i], cs[i + 1], cs[i + 2], cs[i + 3]]);
                    i += 4;
                    n
                };
                if self.stack.len() < 64 {
                    self.stack.push(n as f64);
                }
                continue;
            }
            let s = std::mem::take(&mut self.stack);
            let a = |k: usize| s.get(k).copied().unwrap_or(0.0);
            match v {
                1 | 3 => {}
                4 => self.mv(pb, 0.0, a(0)),
                5 => self.ln(pb, a(0), a(1)),
                6 => self.ln(pb, a(0), 0.0),
                7 => self.ln(pb, 0.0, a(0)),
                8 => self.cv(pb, a(0), a(1), a(2), a(3), a(4), a(5)),
                9 => {
                    if self.open {
                        pb.close();
                        self.open = false;
                    }
                }
                10 => {
                    let idx = a(s.len().saturating_sub(1)) as usize;
                    // Remaining operands stay on the stack for the subr.
                    self.stack = s[..s.len().saturating_sub(1)].to_vec();
                    if let Some(sub) = font.subrs.get(idx) {
                        let sub = sub.clone();
                        self.run(font, &sub, pb, depth + 1);
                    }
                    continue;
                }
                11 => {
                    self.stack = s;
                    return;
                }
                12 => {
                    let e = *cs.get(i).unwrap_or(&0);
                    i += 1;
                    match e {
                        6 => {
                            self.seac = Some((a(0), a(1), a(2), a(3) as i64, a(4) as i64));
                            self.done = true;
                            return;
                        }
                        7 => {
                            self.x = a(0);
                            self.y = a(1);
                            self.width = a(2);
                        }
                        12 => {
                            let n = s.len();
                            let mut s2 = s.clone();
                            if n >= 2 {
                                let d = if s2[n - 1] != 0.0 { s2[n - 2] / s2[n - 1] } else { 0.0 };
                                s2.truncate(n - 2);
                                s2.push(d);
                            }
                            self.stack = s2;
                            continue;
                        }
                        16 => {
                            // callothersubr: othersubr# n args...
                            let n = s.len();
                            if n < 2 {
                                continue;
                            }
                            let num = s[n - 1] as i32;
                            let cnt = (s[n - 2] as usize).min(n - 2);
                            let args: Vec<f64> = s[n - 2 - cnt..n - 2].to_vec();
                            let rest = s[..n - 2 - cnt].to_vec();
                            match num {
                                1 => {
                                    self.flex = Some(Vec::new());
                                }
                                2 => {}
                                0 => {
                                    if let Some(pts) = self.flex.take() {
                                        // pts[0] is the reference point; then 6 curve points.
                                        if pts.len() >= 7 {
                                            let (sx, sy) = (self.x, self.y);
                                            let start = (pts[0].0, pts[0].1);
                                            let _ = start;
                                            // Current point before flex is the one before pts[0].
                                            let p = &pts[1..7];
                                            let (ox, oy) = self.offset;
                                            if !self.open {
                                                pb.move_to((sx + ox) as f32, (sy + oy) as f32);
                                                self.open = true;
                                            }
                                            pb.cubic_to(
                                                (p[0].0 + ox) as f32,
                                                (p[0].1 + oy) as f32,
                                                (p[1].0 + ox) as f32,
                                                (p[1].1 + oy) as f32,
                                                (p[2].0 + ox) as f32,
                                                (p[2].1 + oy) as f32,
                                            );
                                            pb.cubic_to(
                                                (p[3].0 + ox) as f32,
                                                (p[3].1 + oy) as f32,
                                                (p[4].0 + ox) as f32,
                                                (p[4].1 + oy) as f32,
                                                (p[5].0 + ox) as f32,
                                                (p[5].1 + oy) as f32,
                                            );
                                            self.x = p[5].0;
                                            self.y = p[5].1;
                                        }
                                        // The flex end point is left for "pop pop setcurrentpoint".
                                        self.ps = vec![self.y, self.x];
                                    }
                                }
                                _ => {
                                    // Unknown/hint replacement: return the args for `pop`.
                                    self.ps = args.iter().rev().copied().collect();
                                }
                            }
                            if num == 1 || num == 2 {
                                self.ps.clear();
                            }
                            self.stack = rest;
                            continue;
                        }
                        17 => {
                            let v = self.ps.pop().unwrap_or(0.0);
                            self.stack = s;
                            self.stack.push(v);
                            continue;
                        }
                        33 => {
                            self.x = a(0);
                            self.y = a(1);
                        }
                        _ => {}
                    }
                }
                13 => {
                    self.x = a(0);
                    self.y = 0.0;
                    self.width = a(1);
                }
                14 => {
                    if self.open {
                        pb.close();
                        self.open = false;
                    }
                    self.done = true;
                    return;
                }
                21 => self.mv(pb, a(0), a(1)),
                22 => self.mv(pb, a(0), 0.0),
                30 => self.cv(pb, 0.0, a(0), a(1), a(2), a(3), 0.0),
                31 => self.cv(pb, a(0), 0.0, a(1), a(2), 0.0, a(3)),
                _ => {}
            }
        }
    }
}
