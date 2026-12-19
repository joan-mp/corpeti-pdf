//! Compact Font Format: parsed once, Type 2 charstrings interpreted directly
//! into tiny-skia paths. Every operator (including the deprecated and
//! arithmetic ones) is handled; malformed glyphs yield what was drawn so far.

use std::sync::Arc;
use tiny_skia::PathBuilder;

#[derive(Clone, Copy, Default)]
struct Index {
    count: u32,
    off_size: u8,
    /// Position of the offset array.
    offsets: usize,
    /// Position of byte "offset 1" (data start - 1).
    base: usize,
}

impl Index {
    fn parse(d: &[u8], pos: usize) -> Option<(Index, usize)> {
        let count = u16::from_be_bytes([*d.get(pos)?, *d.get(pos + 1)?]) as u32;
        if count == 0 {
            return Some((Index::default(), pos + 2));
        }
        let off_size = *d.get(pos + 2)?;
        if !(1..=4).contains(&off_size) {
            return None;
        }
        let offsets = pos + 3;
        let base = offsets + (count as usize + 1) * off_size as usize - 1;
        let idx = Index { count, off_size, offsets, base };
        let end = base + idx.offset(d, count)?;
        Some((idx, end))
    }
    fn offset(&self, d: &[u8], i: u32) -> Option<usize> {
        let p = self.offsets + i as usize * self.off_size as usize;
        let b = d.get(p..p + self.off_size as usize)?;
        Some(b.iter().fold(0usize, |a, &x| a << 8 | x as usize))
    }
    fn get<'a>(&self, d: &'a [u8], i: u32) -> Option<&'a [u8]> {
        if i >= self.count {
            return None;
        }
        let a = self.base + self.offset(d, i)?;
        let b = self.base + self.offset(d, i + 1)?;
        d.get(a..b.max(a))
    }
}

/// DICT parsing: calls f(op, operands) for each entry.
fn parse_dict(d: &[u8], mut f: impl FnMut(u16, &[f64])) {
    let mut ops: Vec<f64> = Vec::with_capacity(48);
    let mut i = 0;
    while i < d.len() {
        let b0 = d[i];
        match b0 {
            0..=21 => {
                let op = if b0 == 12 {
                    i += 1;
                    1200 + *d.get(i).unwrap_or(&0) as u16
                } else {
                    b0 as u16
                };
                f(op, &ops);
                ops.clear();
                i += 1;
            }
            28 => {
                if i + 2 >= d.len() {
                    break;
                }
                ops.push(i16::from_be_bytes([d[i + 1], d[i + 2]]) as f64);
                i += 3;
            }
            29 => {
                if i + 4 >= d.len() {
                    break;
                }
                ops.push(i32::from_be_bytes([d[i + 1], d[i + 2], d[i + 3], d[i + 4]]) as f64);
                i += 5;
            }
            30 => {
                // Real number: nibbles.
                let mut s = String::new();
                i += 1;
                'r: while i < d.len() {
                    for nib in [d[i] >> 4, d[i] & 15] {
                        match nib {
                            0..=9 => s.push((b'0' + nib) as char),
                            0xa => s.push('.'),
                            0xb => s.push('E'),
                            0xc => s.push_str("E-"),
                            0xe => s.push('-'),
                            0xf => {
                                i += 1;
                                break 'r;
                            }
                            _ => {}
                        }
                    }
                    i += 1;
                }
                ops.push(s.parse().unwrap_or(0.0));
            }
            32..=246 => {
                ops.push(b0 as f64 - 139.0);
                i += 1;
            }
            247..=250 => {
                ops.push(((b0 as f64 - 247.0) * 256.0) + *d.get(i + 1).unwrap_or(&0) as f64 + 108.0);
                i += 2;
            }
            251..=254 => {
                ops.push(-((b0 as f64 - 251.0) * 256.0) - *d.get(i + 1).unwrap_or(&0) as f64 - 108.0);
                i += 2;
            }
            _ => i += 1,
        }
        if ops.len() > 64 {
            ops.clear();
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Private {
    subrs: Index,
    default_w: f64,
    nominal_w: f64,
}

enum FdSelect {
    None,
    Format0(usize),
    Format3 { pos: usize, n: usize },
}

pub struct Cff {
    data: Arc<[u8]>,
    charstrings: Index,
    gsubrs: Index,
    privs: Vec<Private>,
    fd_select: FdSelect,
    pub matrix: [f64; 6],
    /// Per private dictionary: size relative to `matrix`.
    sizes: Vec<f32>,
    pub is_cid: bool,
}

fn parse_private(d: &[u8], size: usize, off: usize) -> Private {
    let mut p = Private::default();
    let Some(pd) = d.get(off..off.saturating_add(size).min(d.len())) else { return p };
    let mut subrs_off = None;
    parse_dict(pd, |op, a| match op {
        19 => subrs_off = a.last().map(|&v| v as usize),
        20 => p.default_w = a.last().copied().unwrap_or(0.0),
        21 => p.nominal_w = a.last().copied().unwrap_or(0.0),
        _ => {}
    });
    if let Some(so) = subrs_off {
        if let Some((idx, _)) = Index::parse(d, off + so) {
            p.subrs = idx;
        }
    }
    p
}

impl Cff {
    pub fn parse(data: Arc<[u8]>) -> Option<Cff> {
        let d = &data[..];
        if d.len() < 4 || d[0] != 1 {
            return None;
        }
        let hdr = d[2] as usize;
        let (_names, p) = Index::parse(d, hdr)?;
        let (tops, p) = Index::parse(d, p)?;
        let (_strings, p) = Index::parse(d, p)?;
        let (gsubrs, _) = Index::parse(d, p).unwrap_or((Index::default(), p));
        let top = tops.get(d, 0)?;
        let mut cs_off = None;
        let mut priv_ = None;
        let mut matrix = [0.0f64; 6];
        let mut sizes = Vec::new();
        let mut is_cid = false;
        let mut fd_array = None;
        let mut fd_sel = None;
        parse_dict(top, |op, a| match op {
            17 => cs_off = a.last().map(|&v| v as usize),
            18 if a.len() >= 2 => priv_ = Some((a[0] as usize, a[1] as usize)),
            1207 if a.len() >= 6 => matrix.copy_from_slice(&a[..6]),
            1230 => is_cid = true,
            1236 => fd_array = a.last().map(|&v| v as usize),
            1237 => fd_sel = a.last().map(|&v| v as usize),
            _ => {}
        });
        let (charstrings, _) = Index::parse(d, cs_off?)?;
        let mut privs = Vec::new();
        let mut fd_select = FdSelect::None;
        if let (true, Some(fa)) = (is_cid, fd_array) {
            if let Some((fds, _)) = Index::parse(d, fa) {
                for i in 0..fds.count {
                    let fd = fds.get(d, i).unwrap_or(&[]);
                    let (mut pr, mut m) = (None, [0.0f64; 6]);
                    parse_dict(fd, |op, a| match op {
                        18 if a.len() >= 2 => pr = Some((a[0] as usize, a[1] as usize)),
                        1207 if a.len() >= 6 => m.copy_from_slice(&a[..6]),
                        _ => {}
                    });
                    // One of the two matrices usually is the identity or absent.
                    let (own, top) = (m[0].abs(), matrix[0].abs());
                    sizes.push(if own == 0.0 {
                        if top == 0.0 { 0.001 } else { top }
                    } else if top == 0.0 || own * top < 1e-5 {
                        own
                    } else {
                        own * top
                    });
                    privs.push(pr.map(|(s, o)| parse_private(d, s, o)).unwrap_or_default());
                }
            }
            if let Some(fs) = fd_sel {
                fd_select = match d.get(fs) {
                    Some(0) => FdSelect::Format0(fs + 1),
                    Some(3) => {
                        let n = u16::from_be_bytes([*d.get(fs + 1)?, *d.get(fs + 2)?]) as usize;
                        FdSelect::Format3 { pos: fs + 3, n }
                    }
                    _ => FdSelect::None,
                };
            }
        }
        if privs.is_empty() {
            privs.push(priv_.map(|(s, o)| parse_private(d, s, o)).unwrap_or_default());
        }
        if matrix.iter().any(|v| !v.is_finite()) || matrix[0] == 0.0 && matrix[1] == 0.0 {
            let k = sizes.first().copied().filter(|k| k.is_finite()).unwrap_or(0.001);
            matrix = [k, 0.0, 0.0, k, 0.0, 0.0];
        }
        let sizes = sizes.iter().map(|k| (k / matrix[0].abs()) as f32).map(|k| if k.is_finite() && k > 0.0 { k } else { 1.0 }).collect();
        Some(Cff { data, charstrings, gsubrs, privs, fd_select, matrix, sizes, is_cid })
    }

    pub fn num_glyphs(&self) -> u32 {
        self.charstrings.count
    }

    fn fd_of(&self, gid: u32) -> usize {
        let d = &self.data[..];
        let fd = match self.fd_select {
            FdSelect::None => 0,
            FdSelect::Format0(p) => *d.get(p + gid as usize).unwrap_or(&0) as usize,
            FdSelect::Format3 { pos, n } => {
                // Ranges: (first u16, fd u8), sorted; binary search.
                let first = |i: usize| -> u32 {
                    let p = pos + i * 3;
                    d.get(p..p + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as u32).unwrap_or(u32::MAX)
                };
                let (mut lo, mut hi) = (0usize, n);
                while lo + 1 < hi {
                    let mid = (lo + hi) / 2;
                    if first(mid) <= gid {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                *d.get(pos + lo * 3 + 2).unwrap_or(&0) as usize
            }
        };
        fd.min(self.privs.len() - 1)
    }

    /// Draw glyph `gid` into `pb`. Returns the advance width (font units).
    /// `seac` maps a StandardEncoding code to a gid (for accented composites).
    pub fn outline(&self, gid: u32, pb: &mut PathBuilder, seac: &dyn Fn(u8) -> Option<u32>) -> Option<f64> {
        let cs = self.charstrings.get(&self.data, gid)?;
        let fd = self.fd_of(gid);
        let pr = self.privs[fd];
        let size = self.sizes.get(fd).copied().unwrap_or(1.0);
        let mut own = PathBuilder::new();
        let mut st = State::new(self, pr, if size == 1.0 { &mut *pb } else { &mut own });
        st.run(cs, 0, seac, 0);
        st.finish();
        let width = st.width.unwrap_or(pr.default_w);
        if let Some(p) = own.finish().and_then(|p| p.transform(tiny_skia::Transform::from_scale(size, size))) {
            pb.push_path(&p);
        }
        Some(width * size as f64)
    }
}

fn bias(count: u32) -> i64 {
    if count < 1240 {
        107
    } else if count < 33900 {
        1131
    } else {
        32768
    }
}

struct State<'a> {
    cff: &'a Cff,
    pr: Private,
    pb: &'a mut PathBuilder,
    stack: Vec<f64>,
    trans: [f64; 32],
    x: f64,
    y: f64,
    nstems: usize,
    width: Option<f64>,
    open: bool,
    done: bool,
    ox: f64,
    oy: f64,
}

impl<'a> State<'a> {
    fn new(cff: &'a Cff, pr: Private, pb: &'a mut PathBuilder) -> Self {
        State { cff, pr, pb, stack: Vec::with_capacity(64), trans: [0.0; 32], x: 0.0, y: 0.0, nstems: 0, width: None, open: false, done: false, ox: 0.0, oy: 0.0 }
    }

    fn take_width(&mut self, even_args: bool) {
        if self.width.is_none() {
            let extra = if even_args { self.stack.len() % 2 == 1 } else { false };
            if extra {
                self.width = Some(self.pr.nominal_w + self.stack[0]);
                self.stack.remove(0);
            } else {
                self.width = Some(self.pr.default_w);
            }
        }
    }

    fn width_if(&mut self, expected: usize) {
        if self.width.is_none() {
            if self.stack.len() > expected {
                self.width = Some(self.pr.nominal_w + self.stack[0]);
                self.stack.remove(0);
            } else {
                self.width = Some(self.pr.default_w);
            }
        }
    }

    fn move_to(&mut self, x: f64, y: f64) {
        if self.open {
            self.pb.close();
        }
        self.x = x;
        self.y = y;
        self.pb.move_to((x + self.ox) as f32, (y + self.oy) as f32);
        self.open = true;
    }
    fn line_to(&mut self, x: f64, y: f64) {
        if !self.open {
            let (cx, cy) = (self.x, self.y);
            self.move_to(cx, cy);
        }
        self.x = x;
        self.y = y;
        self.pb.line_to((x + self.ox) as f32, (y + self.oy) as f32);
    }
    fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x: f64, y: f64) {
        if !self.open {
            let (cx, cy) = (self.x, self.y);
            self.move_to(cx, cy);
        }
        self.x = x;
        self.y = y;
        let (ox, oy) = (self.ox, self.oy);
        self.pb.cubic_to((x1 + ox) as f32, (y1 + oy) as f32, (x2 + ox) as f32, (y2 + oy) as f32, (x + ox) as f32, (y + oy) as f32);
    }
    fn finish(&mut self) {
        if self.open {
            self.pb.close();
            self.open = false;
        }
    }

    fn rcurve(&mut self, a: &[f64]) {
        let (x1, y1) = (self.x + a[0], self.y + a[1]);
        let (x2, y2) = (x1 + a[2], y1 + a[3]);
        let (x3, y3) = (x2 + a[4], y2 + a[5]);
        self.curve_to(x1, y1, x2, y2, x3, y3);
    }

    fn run(&mut self, code: &[u8], depth: u32, seac: &dyn Fn(u8) -> Option<u32>, _lvl: u32) {
        if depth > 10 {
            return;
        }
        let d = &self.cff.data;
        let mut i = 0;
        while i < code.len() && !self.done {
            let b0 = code[i];
            i += 1;
            match b0 {
                32..=246 => self.stack.push(b0 as f64 - 139.0),
                247..=250 => {
                    let b1 = *code.get(i).unwrap_or(&0) as f64;
                    i += 1;
                    self.stack.push((b0 as f64 - 247.0) * 256.0 + b1 + 108.0);
                }
                251..=254 => {
                    let b1 = *code.get(i).unwrap_or(&0) as f64;
                    i += 1;
                    self.stack.push(-(b0 as f64 - 251.0) * 256.0 - b1 - 108.0);
                }
                28 => {
                    let v = i16::from_be_bytes([*code.get(i).unwrap_or(&0), *code.get(i + 1).unwrap_or(&0)]);
                    i += 2;
                    self.stack.push(v as f64);
                }
                255 => {
                    let b = [*code.get(i).unwrap_or(&0), *code.get(i + 1).unwrap_or(&0), *code.get(i + 2).unwrap_or(&0), *code.get(i + 3).unwrap_or(&0)];
                    i += 4;
                    self.stack.push(i32::from_be_bytes(b) as f64 / 65536.0);
                }
                1 | 3 | 18 | 23 => {
                    // hstem vstem hstemhm vstemhm
                    self.take_width(true);
                    self.nstems += self.stack.len() / 2;
                    self.stack.clear();
                }
                19 | 20 => {
                    // hintmask cntrmask: pending args are implicit vstems.
                    self.take_width(true);
                    self.nstems += self.stack.len() / 2;
                    self.stack.clear();
                    i += self.nstems.div_ceil(8);
                }
                21 => {
                    self.width_if(2);
                    let (dx, dy) = (self.stack.first().copied().unwrap_or(0.0), self.stack.get(1).copied().unwrap_or(0.0));
                    let (x, y) = (self.x + dx, self.y + dy);
                    self.move_to(x, y);
                    self.stack.clear();
                }
                22 => {
                    self.width_if(1);
                    let x = self.x + self.stack.first().copied().unwrap_or(0.0);
                    let y = self.y;
                    self.move_to(x, y);
                    self.stack.clear();
                }
                4 => {
                    self.width_if(1);
                    let y = self.y + self.stack.first().copied().unwrap_or(0.0);
                    let x = self.x;
                    self.move_to(x, y);
                    self.stack.clear();
                }
                5 => {
                    let s = std::mem::take(&mut self.stack);
                    for p in s.chunks_exact(2) {
                        let (x, y) = (self.x + p[0], self.y + p[1]);
                        self.line_to(x, y);
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                6 | 7 => {
                    let mut horiz = b0 == 6;
                    let s = std::mem::take(&mut self.stack);
                    for &v in &s {
                        let (x, y) = if horiz { (self.x + v, self.y) } else { (self.x, self.y + v) };
                        self.line_to(x, y);
                        horiz = !horiz;
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                8 => {
                    let s = std::mem::take(&mut self.stack);
                    for c in s.chunks_exact(6) {
                        self.rcurve(c);
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                24 => {
                    // rcurveline
                    let s = std::mem::take(&mut self.stack);
                    let n = s.len();
                    let mut k = 0;
                    while n >= k + 8 {
                        self.rcurve(&s[k..k + 6]);
                        k += 6;
                    }
                    if n >= k + 2 {
                        let (x, y) = (self.x + s[k], self.y + s[k + 1]);
                        self.line_to(x, y);
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                25 => {
                    // rlinecurve
                    let s = std::mem::take(&mut self.stack);
                    let n = s.len();
                    let mut k = 0;
                    while n >= k + 8 {
                        let (x, y) = (self.x + s[k], self.y + s[k + 1]);
                        self.line_to(x, y);
                        k += 2;
                    }
                    if n >= k + 6 {
                        self.rcurve(&s[k..k + 6]);
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                26 | 27 => {
                    // vvcurveto / hhcurveto
                    let s = std::mem::take(&mut self.stack);
                    let mut k = 0;
                    let mut d1 = 0.0;
                    if s.len() % 4 == 1 {
                        d1 = s[0];
                        k = 1;
                    }
                    while k + 4 <= s.len() {
                        if b0 == 27 {
                            let (x1, y1) = (self.x + s[k], self.y + d1);
                            let (x2, y2) = (x1 + s[k + 1], y1 + s[k + 2]);
                            let (x3, y3) = (x2 + s[k + 3], y2);
                            self.curve_to(x1, y1, x2, y2, x3, y3);
                        } else {
                            let (x1, y1) = (self.x + d1, self.y + s[k]);
                            let (x2, y2) = (x1 + s[k + 1], y1 + s[k + 2]);
                            let (x3, y3) = (x2, y2 + s[k + 3]);
                            self.curve_to(x1, y1, x2, y2, x3, y3);
                        }
                        d1 = 0.0;
                        k += 4;
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                30 | 31 => {
                    // vhcurveto / hvcurveto
                    let s = std::mem::take(&mut self.stack);
                    let mut horiz = b0 == 31;
                    let mut k = 0;
                    let n = s.len();
                    while k + 4 <= n {
                        let last = n - k == 5;
                        let f = if last { s[k + 4] } else { 0.0 };
                        if horiz {
                            let (x1, y1) = (self.x + s[k], self.y);
                            let (x2, y2) = (x1 + s[k + 1], y1 + s[k + 2]);
                            let (x3, y3) = (x2 + f, y2 + s[k + 3]);
                            self.curve_to(x1, y1, x2, y2, x3, y3);
                        } else {
                            let (x1, y1) = (self.x, self.y + s[k]);
                            let (x2, y2) = (x1 + s[k + 1], y1 + s[k + 2]);
                            let (x3, y3) = (x2 + s[k + 3], y2 + f);
                            self.curve_to(x1, y1, x2, y2, x3, y3);
                        }
                        k += if last { 5 } else { 4 };
                        horiz = !horiz;
                    }
                    self.stack = s;
                    self.stack.clear();
                }
                10 | 29 => {
                    // callsubr / callgsubr
                    let Some(v) = self.stack.pop() else { return };
                    let idx = if b0 == 10 { self.pr.subrs } else { self.cff.gsubrs };
                    let n = v as i64 + bias(idx.count);
                    if n < 0 {
                        return;
                    }
                    if let Some(sub) = idx.get(d, n as u32) {
                        self.run(sub, depth + 1, seac, _lvl);
                    }
                }
                11 => return,
                14 => {
                    // endchar (optionally seac)
                    if self.width.is_none() && (self.stack.len() == 1 || self.stack.len() == 5) {
                        self.width = Some(self.pr.nominal_w + self.stack[0]);
                        self.stack.remove(0);
                    } else if self.width.is_none() {
                        self.width = Some(self.pr.default_w);
                    }
                    if self.stack.len() >= 4 {
                        let n = self.stack.len();
                        let (adx, ady, bchar, achar) = (self.stack[n - 4], self.stack[n - 3], self.stack[n - 2] as u8, self.stack[n - 1] as u8);
                        self.finish();
                        if depth < 8 {
                            if let Some(bg) = seac(bchar) {
                                if let Some(c) = self.cff.charstrings.get(d, bg) {
                                    self.sub_glyph(c, 0.0, 0.0, seac);
                                }
                            }
                            if let Some(ag) = seac(achar) {
                                if let Some(c) = self.cff.charstrings.get(d, ag) {
                                    self.sub_glyph(c, adx, ady, seac);
                                }
                            }
                        }
                    }
                    self.finish();
                    self.done = true;
                    return;
                }
                12 => {
                    let b1 = *code.get(i).unwrap_or(&0);
                    i += 1;
                    self.escape(b1);
                }
                _ => {
                    // Reserved: ignore, clear.
                    self.stack.clear();
                }
            }
            if self.stack.len() > 513 {
                self.stack.clear();
            }
        }
    }

    /// Accent/base component of a seac composite, drawn with an offset.
    fn sub_glyph(&mut self, code: &[u8], dx: f64, dy: f64, seac: &dyn Fn(u8) -> Option<u32>) {
        let saved = (self.x, self.y, self.nstems, self.width, self.ox, self.oy);
        self.x = 0.0;
        self.y = 0.0;
        self.nstems = 0;
        self.width = Some(0.0);
        self.ox = dx;
        self.oy = dy;
        self.stack.clear();
        self.done = false;
        self.run(code, 9, seac, 0);
        self.finish();
        self.done = false;
        self.x = saved.0;
        self.y = saved.1;
        self.nstems = saved.2;
        self.width = saved.3;
        self.ox = saved.4;
        self.oy = saved.5;
    }

    fn pop(&mut self) -> f64 {
        self.stack.pop().unwrap_or(0.0)
    }

    fn escape(&mut self, op: u8) {
        match op {
            0 => self.stack.clear(), // dotsection
            3 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push((a != 0.0 && b != 0.0) as u8 as f64);
            }
            4 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push((a != 0.0 || b != 0.0) as u8 as f64);
            }
            5 => {
                let a = self.pop();
                self.stack.push((a == 0.0) as u8 as f64);
            }
            9 => {
                let a = self.pop();
                self.stack.push(a.abs());
            }
            10 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push(a + b);
            }
            11 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push(a - b);
            }
            12 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push(if b != 0.0 { a / b } else { 0.0 });
            }
            14 => {
                let a = self.pop();
                self.stack.push(-a);
            }
            15 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push((a == b) as u8 as f64);
            }
            18 => {
                self.pop();
            }
            20 => {
                let (i, v) = (self.pop(), self.pop());
                if (0.0..32.0).contains(&i) {
                    self.trans[i as usize] = v;
                }
            }
            21 => {
                let i = self.pop();
                let v = if (0.0..32.0).contains(&i) { self.trans[i as usize] } else { 0.0 };
                self.stack.push(v);
            }
            22 => {
                let (v2, v1, s2, s1) = (self.pop(), self.pop(), self.pop(), self.pop());
                let _ = (s1, s2);
                self.stack.push(if v1 <= v2 { s1 } else { s2 });
            }
            23 => self.stack.push(0.5),
            24 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push(a * b);
            }
            26 => {
                let a = self.pop();
                self.stack.push(a.max(0.0).sqrt());
            }
            27 => {
                let a = self.pop();
                self.stack.push(a);
                self.stack.push(a);
            }
            28 => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.push(b);
                self.stack.push(a);
            }
            29 => {
                let i = self.pop();
                let n = self.stack.len();
                let v = if i < 0.0 {
                    self.stack.last().copied().unwrap_or(0.0)
                } else {
                    let k = i as usize;
                    if k < n {
                        self.stack[n - 1 - k]
                    } else {
                        0.0
                    }
                };
                self.stack.push(v);
            }
            30 => {
                let j = self.pop() as i64;
                let nn = self.pop() as i64;
                let len = self.stack.len() as i64;
                if nn > 0 && nn <= len {
                    let start = (len - nn) as usize;
                    let seg = &mut self.stack[start..];
                    let r = j.rem_euclid(nn) as usize;
                    seg.rotate_right(r);
                }
            }
            34 => {
                // hflex: dx1 dx2 dy2 dx3 dx4 dx5 dx6
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 7 {
                    let y0 = self.y;
                    let (x1, y1) = (self.x + s[0], y0);
                    let (x2, y2) = (x1 + s[1], y1 + s[2]);
                    let (x3, y3) = (x2 + s[3], y2);
                    self.curve_to(x1, y1, x2, y2, x3, y3);
                    let (x4, y4) = (x3 + s[4], y3);
                    let (x5, y5) = (x4 + s[5], y0);
                    let (x6, y6) = (x5 + s[6], y0);
                    self.curve_to(x4, y4, x5, y5, x6, y6);
                }
                self.stack = s;
                self.stack.clear();
            }
            35 => {
                // flex: 12 args + fd
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 12 {
                    self.rcurve(&s[0..6]);
                    self.rcurve(&s[6..12]);
                }
                self.stack = s;
                self.stack.clear();
            }
            36 => {
                // hflex1: dx1 dy1 dx2 dy2 dx3 dx4 dx5 dy5 dx6
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 9 {
                    let y0 = self.y;
                    let (x1, y1) = (self.x + s[0], self.y + s[1]);
                    let (x2, y2) = (x1 + s[2], y1 + s[3]);
                    let (x3, y3) = (x2 + s[4], y2);
                    self.curve_to(x1, y1, x2, y2, x3, y3);
                    let (x4, y4) = (x3 + s[5], y3);
                    let (x5, y5) = (x4 + s[6], y4 + s[7]);
                    let (x6, y6) = (x5 + s[8], y0);
                    self.curve_to(x4, y4, x5, y5, x6, y6);
                }
                self.stack = s;
                self.stack.clear();
            }
            37 => {
                // flex1: dx1 dy1 ... dx5 dy5 d6
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 11 {
                    let (sx, sy) = (self.x, self.y);
                    let (x1, y1) = (sx + s[0], sy + s[1]);
                    let (x2, y2) = (x1 + s[2], y1 + s[3]);
                    let (x3, y3) = (x2 + s[4], y2 + s[5]);
                    self.curve_to(x1, y1, x2, y2, x3, y3);
                    let (x4, y4) = (x3 + s[6], y3 + s[7]);
                    let (x5, y5) = (x4 + s[8], y4 + s[9]);
                    let (dx, dy) = (x5 - sx, y5 - sy);
                    let (x6, y6) = if dx.abs() > dy.abs() { (x5 + s[10], sy) } else { (sx, y5 + s[10]) };
                    self.curve_to(x4, y4, x5, y5, x6, y6);
                }
                self.stack = s;
                self.stack.clear();
            }
            _ => self.stack.clear(),
        }
    }
}
