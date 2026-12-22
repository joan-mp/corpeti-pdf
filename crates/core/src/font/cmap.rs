//! CMaps: byte codes to CIDs for composite fonts.

use crate::parse::Parser;
use crate::object::Object;
use std::sync::Arc;

#[derive(Debug, Default, Clone)]
pub struct CMap {
    /// (bytes, lo, hi)
    pub codespace: Vec<(u8, u32, u32)>,
    /// Sorted by key = (nbytes << 32 | lo): (key_lo, hi, cid_start)
    pub ranges: Vec<(u64, u32, u32)>,
    pub vertical: bool,
    pub identity: bool,
}

#[cfg(not(windows))]
fn predef_dirs() -> &'static [&'static str] {
    &["/usr/share/poppler/cMap", "/usr/share/fonts/cmap", "/usr/share/ghostscript/Resource/CMap"]
}

/// Windows has none: those of poppler-data, if they are beside the program.
#[cfg(windows)]
fn predef_dirs() -> Vec<String> {
    super::fallback::beside_program("poppler\\cMap").into_iter().collect()
}

impl CMap {
    pub fn identity(vertical: bool) -> CMap {
        CMap { codespace: vec![(2, 0, 0xFFFF)], ranges: Vec::new(), vertical, identity: true }
    }

    /// A predefined CMap by name.
    pub fn predefined(name: &str) -> Option<CMap> {
        match name {
            "Identity-H" => return Some(CMap::identity(false)),
            "Identity-V" => return Some(CMap::identity(true)),
            _ => {}
        }
        if name.contains('/') || name.contains("..") {
            return None;
        }
        for dir in predef_dirs() {
            let direct = format!("{dir}/{name}");
            if let Ok(d) = std::fs::read(&direct) {
                return Some(CMap::parse(&d, 0));
            }
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path().join(name);
                    if let Ok(d) = std::fs::read(&p) {
                        return Some(CMap::parse(&d, 0));
                    }
                }
            }
        }
        None
    }

    pub fn parse(data: &[u8], depth: u32) -> CMap {
        let mut cm = CMap::default();
        let mut p = Parser::new(data, 0);
        let mut operands: Vec<Object> = Vec::new();
        loop {
            p.skip_ws();
            if p.at_end() {
                break;
            }
            let c = data[p.pos];
            if matches!(c, b'/' | b'(' | b'<' | b'[') {
                match p.parse_object(0) {
                    Ok(o) => operands.push(o),
                    Err(_) => p.pos += 1,
                }
                continue;
            }
            if matches!(c, b']' | b'>' | b')' | b'{' | b'}') {
                p.pos += 1;
                continue;
            }
            let t = p.token();
            if t.is_empty() {
                p.pos += 1;
                continue;
            }
            match t {
                b"begincodespacerange" | b"begincidrange" | b"begincidchar" | b"beginnotdefrange" => {
                    let kind = t.to_vec();
                    let mut items: Vec<Object> = Vec::new();
                    loop {
                        p.skip_ws();
                        if p.at_end() {
                            break;
                        }
                        let save = p.pos;
                        match p.parse_object(0) {
                            Ok(o) => items.push(o),
                            Err(_) => {
                                p.pos = save;
                                let t2 = p.token();
                                if t2.starts_with(b"end") || t2.is_empty() {
                                    if t2.is_empty() {
                                        p.pos += 1;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    match kind.as_slice() {
                        b"begincodespacerange" => {
                            for pair in items.chunks(2) {
                                if let (Some(lo), Some(hi)) = (pair[0].as_str_bytes(), pair.get(1).and_then(|o| o.as_str_bytes())) {
                                    cm.codespace.push((lo.len().clamp(1, 4) as u8, be(lo), be(hi)));
                                }
                            }
                        }
                        b"begincidrange" => {
                            for tr in items.chunks(3) {
                                if tr.len() < 3 {
                                    break;
                                }
                                if let (Some(lo), Some(hi), Some(cid)) = (tr[0].as_str_bytes(), tr[1].as_str_bytes(), tr[2].as_i64()) {
                                    let n = lo.len().clamp(1, 4) as u64;
                                    cm.ranges.push((n << 32 | be(lo) as u64, be(hi), cid as u32));
                                }
                            }
                        }
                        b"begincidchar" => {
                            for pr in items.chunks(2) {
                                if pr.len() < 2 {
                                    break;
                                }
                                if let (Some(code), Some(cid)) = (pr[0].as_str_bytes(), pr[1].as_i64()) {
                                    let n = code.len().clamp(1, 4) as u64;
                                    let v = be(code);
                                    cm.ranges.push((n << 32 | v as u64, v, cid as u32));
                                }
                            }
                        }
                        _ => {}
                    }
                    operands.clear();
                }
                b"usecmap" => {
                    if let Some(name) = operands.last().and_then(|o| o.as_name()) {
                        if depth < 8 {
                            if let Some(parent) = CMap::predefined(std::str::from_utf8(name).unwrap_or("")) {
                                cm.codespace.extend(parent.codespace);
                                cm.ranges.extend(parent.ranges);
                                cm.vertical |= parent.vertical;
                                cm.identity |= parent.identity && cm.ranges.is_empty();
                            }
                        }
                    }
                    operands.clear();
                }
                b"def" => {
                    if operands.len() >= 2 {
                        if operands[operands.len() - 2].as_name() == Some(b"WMode") {
                            cm.vertical = operands[operands.len() - 1].as_i64() == Some(1);
                        }
                    }
                    operands.clear();
                }
                _ => {
                    if let Some(crate::parse::Num::Int(i)) = crate::parse::parse_num(t) {
                        operands.push(Object::Int(i));
                    } else {
                        operands.clear();
                    }
                }
            }
        }
        cm.ranges.sort_by_key(|r| r.0);
        if cm.codespace.is_empty() {
            cm.codespace.push((2, 0, 0xFFFF));
        }
        cm
    }

    /// Decode one code at `s[*pos..]`: returns (code, cid).
    #[inline]
    pub fn decode(&self, s: &[u8], pos: &mut usize) -> (u32, u32) {
        let rest = &s[*pos..];
        let mut n_match = 0usize;
        let mut code = 0u32;
        for n in 1..=4usize.min(rest.len()) {
            let v = be(&rest[..n]);
            if self.codespace.iter().any(|&(nb, lo, hi)| nb as usize == n && (0..n).all(|i| (lo >> (i * 8) & 255..=hi >> (i * 8) & 255).contains(&(v >> (i * 8) & 255)))) {
                n_match = n;
                code = v;
                break;
            }
        }
        if n_match == 0 {
            // Not in any codespace: consume the shortest codespace length.
            let n = self.codespace.iter().map(|c| c.0 as usize).min().unwrap_or(1).min(rest.len()).max(1);
            n_match = n.min(rest.len());
            code = be(&rest[..n_match]);
        }
        *pos += n_match;
        if self.identity && self.ranges.is_empty() {
            return (code, code);
        }
        let key = (n_match as u64) << 32 | code as u64;
        let i = self.ranges.partition_point(|r| r.0 <= key);
        if i > 0 {
            let (k, hi, cid) = self.ranges[i - 1];
            if k >> 32 == n_match as u64 && code <= hi {
                return (code, cid + (code - (k as u32)));
            }
        }
        (code, if self.identity { code } else { 0 })
    }
}

#[inline]
fn be(b: &[u8]) -> u32 {
    b.iter().take(4).fold(0u32, |a, &x| a << 8 | x as u32)
}

pub fn shared(c: CMap) -> Arc<CMap> {
    Arc::new(c)
}
