//! Lexer and object parser over a byte slice (normally the memory-mapped file).

use crate::error::{Error, Result};
use crate::object::{Str, Dict, Name, ObjRef, Object};
use std::sync::Arc;

pub const MAX_DEPTH: u32 = 256;

/// Character classes: 0 = regular, 1 = whitespace, 2 = delimiter.
pub static CLASS: [u8; 256] = {
    let mut t = [0u8; 256];
    t[0] = 1;
    t[9] = 1;
    t[10] = 1;
    t[12] = 1;
    t[13] = 1;
    t[32] = 1;
    t[b'(' as usize] = 2;
    t[b')' as usize] = 2;
    t[b'<' as usize] = 2;
    t[b'>' as usize] = 2;
    t[b'[' as usize] = 2;
    t[b']' as usize] = 2;
    t[b'{' as usize] = 2;
    t[b'}' as usize] = 2;
    t[b'/' as usize] = 2;
    t[b'%' as usize] = 2;
    t
};

#[inline(always)]
pub fn is_ws(c: u8) -> bool {
    CLASS[c as usize] == 1
}
#[inline(always)]
pub fn is_regular(c: u8) -> bool {
    CLASS[c as usize] == 0
}

pub(crate) static POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19,
    1e20, 1e21, 1e22,
];

/// Result of lexing a number token.
pub enum Num {
    Int(i64),
    Real(f64),
}

/// Parse a PDF number from a token made of regular characters. Lenient with
/// malformed input the way real readers are ("--5", "1.2.3", "5-").
#[inline]
pub fn parse_num(tok: &[u8]) -> Option<Num> {
    let mut i = 0;
    let n = tok.len();
    let mut neg = false;
    while i < n && (tok[i] == b'-' || tok[i] == b'+') {
        neg ^= tok[i] == b'-';
        i += 1;
    }
    let mut mant: u64 = 0;
    let mut digits = 0u32;
    let mut frac = 0u32;
    let mut seen_dot = false;
    let mut any = false;
    let start = i;
    while i < n {
        let c = tok[i];
        if c.is_ascii_digit() {
            any = true;
            if digits < 19 {
                mant = mant * 10 + (c - b'0') as u64;
                if mant != 0 {
                    digits += 1;
                }
                if seen_dot {
                    frac += 1;
                }
            } else if !seen_dot {
                // Too many digits: fall back to the slow path.
                return slow_num(&tok[start..], neg);
            }
        } else if c == b'.' && !seen_dot {
            seen_dot = true;
        } else {
            break; // trailing garbage is ignored
        }
        i += 1;
    }
    if !any {
        if seen_dot {
            return Some(Num::Real(0.0));
        }
        return None;
    }
    if !seen_dot {
        let v = mant as i64;
        return Some(Num::Int(if neg { -v } else { v }));
    }
    let v = if mant < (1u64 << 53) && (frac as usize) < POW10.len() {
        mant as f64 / POW10[frac as usize]
    } else {
        return slow_num(&tok[start..], neg);
    };
    Some(Num::Real(if neg { -v } else { v }))
}

fn slow_num(t: &[u8], neg: bool) -> Option<Num> {
    let end = t.iter().position(|&c| !(c.is_ascii_digit() || c == b'.')).unwrap_or(t.len());
    let s = std::str::from_utf8(&t[..end]).ok()?;
    let mut s = s.to_string();
    // Keep only the first dot.
    if let Some(p) = s.find('.') {
        let tail: String = s[p + 1..].chars().filter(|&c| c != '.').collect();
        s = format!("{}.{}", &s[..p], tail);
    }
    if !s.contains('.') {
        if let Ok(v) = s.parse::<i64>() {
            return Some(Num::Int(if neg { -v } else { v }));
        }
    }
    let v: f64 = s.parse().ok()?;
    Some(Num::Real(if neg { -v } else { v }))
}

#[inline]
fn hexval(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub struct Parser<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

impl<'a> Parser<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        // Offsets come from the file: they may point anywhere.
        Parser { data, pos: pos.min(data.len()) }
    }

    #[inline]
    pub fn at_end(&self) -> bool {
        self.pos >= self.data.len()
    }

    #[inline]
    pub fn skip_ws(&mut self) {
        let d = self.data;
        let mut p = self.pos;
        while p < d.len() {
            let c = d[p];
            if is_ws(c) {
                p += 1;
            } else if c == b'%' {
                while p < d.len() && d[p] != b'\n' && d[p] != b'\r' {
                    p += 1;
                }
            } else {
                break;
            }
        }
        self.pos = p;
    }

    #[inline]
    pub fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    /// A run of regular characters (keyword or number), after skipping whitespace.
    #[inline]
    pub fn token(&mut self) -> &'a [u8] {
        self.skip_ws();
        let d = self.data;
        let s = self.pos;
        let mut p = s;
        while p < d.len() && is_regular(d[p]) {
            p += 1;
        }
        self.pos = p;
        &d[s..p]
    }

    pub fn expect_keyword(&mut self, kw: &[u8]) -> bool {
        let save = self.pos;
        if self.token() == kw {
            true
        } else {
            self.pos = save;
            false
        }
    }

    #[inline]
    pub fn read_uint(&mut self) -> Option<u64> {
        let save = self.pos;
        let d = self.data;
        let mut p = self.pos;
        // Fast whitespace skip (comments fall back to skip_ws).
        while p < d.len() && is_ws(d[p]) {
            p += 1;
        }
        if p < d.len() && d[p] == b'%' {
            self.pos = p;
            self.skip_ws();
            p = self.pos;
        }
        let start = p;
        let mut v = 0u64;
        while p < d.len() {
            let dig = d[p].wrapping_sub(b'0');
            if dig >= 10 {
                break;
            }
            v = v.wrapping_mul(10).wrapping_add(dig as u64);
            p += 1;
        }
        let n = p - start;
        if n == 0 || n > 19 || (p < d.len() && is_regular(d[p])) {
            self.pos = save;
            return None;
        }
        self.pos = p;
        Some(v)
    }

    /// `N G obj` header.
    pub fn obj_header(&mut self) -> Option<(u32, u16)> {
        let save = self.pos;
        let r = (|| {
            let n = self.read_uint()?;
            let g = self.read_uint()?;
            if !self.expect_keyword(b"obj") {
                // Tolerate "12 0obj" glued forms.
                return None;
            }
            Some((n as u32, g as u16))
        })();
        if r.is_none() {
            self.pos = save;
        }
        r
    }

    pub fn parse_name(&mut self) -> Name {
        // self.data[self.pos] == '/'
        let d = self.data;
        let mut p = self.pos + 1;
        let s = p;
        let mut has_hash = false;
        while p < d.len() && is_regular(d[p]) {
            has_hash |= d[p] == b'#';
            p += 1;
        }
        self.pos = p;
        if !has_hash {
            return Name::new(&d[s..p]);
        }
        let raw = &d[s..p];
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'#' && i + 2 < raw.len() {
                if let (Some(h), Some(l)) = (hexval(raw[i + 1]), hexval(raw[i + 2])) {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
            }
            out.push(raw[i]);
            i += 1;
        }
        Name::new(&out)
    }

    fn parse_string(&mut self) -> Str {
        // Most are short and stand for themselves.
        let rest = &self.data[self.pos + 1..];
        for (i, &c) in rest.iter().take(64).enumerate() {
            match c {
                b')' => {
                    self.pos += i + 2;
                    return Str::new(&rest[..i]);
                }
                b'(' | b'\\' | b'\r' => break,
                _ => {}
            }
        }
        Str::new(&self.parse_literal_string())
    }

    pub fn parse_literal_string(&mut self) -> Vec<u8> {
        let d = self.data;
        let mut p = self.pos + 1;
        let mut depth = 1u32;
        let mut out = Vec::new();
        while p < d.len() {
            let c = d[p];
            p += 1;
            match c {
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(c);
                }
                b'\\' => {
                    if p >= d.len() {
                        break;
                    }
                    let e = d[p];
                    p += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => {
                            if p < d.len() && d[p] == b'\n' {
                                p += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                if p < d.len() && (b'0'..=b'7').contains(&d[p]) {
                                    v = v * 8 + (d[p] - b'0') as u32;
                                    p += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push(v as u8);
                        }
                        _ => out.push(e),
                    }
                }
                b'\r' => {
                    // EOL normalization inside strings.
                    out.push(b'\n');
                    if p < d.len() && d[p] == b'\n' {
                        p += 1;
                    }
                }
                _ => out.push(c),
            }
        }
        self.pos = p;
        out
    }

    pub fn parse_hex_string(&mut self) -> Vec<u8> {
        let d = self.data;
        let mut p = self.pos + 1;
        let mut out = Vec::new();
        let mut hi: Option<u8> = None;
        while p < d.len() {
            let c = d[p];
            p += 1;
            if c == b'>' {
                break;
            }
            if let Some(v) = hexval(c) {
                match hi {
                    None => hi = Some(v),
                    Some(h) => {
                        out.push(h * 16 + v);
                        hi = None;
                    }
                }
            }
        }
        if let Some(h) = hi {
            out.push(h * 16);
        }
        self.pos = p;
        out
    }

    /// Parse one object. Indirect references `N G R` are recognized.
    pub fn parse_object(&mut self, depth: u32) -> Result<Object> {
        if depth > MAX_DEPTH {
            return Err(Error::Syntax("nesting too deep"));
        }
        self.skip_ws();
        let d = self.data;
        let Some(&c) = d.get(self.pos) else {
            return Err(Error::Syntax("unexpected end of data"));
        };
        match c {
            b'/' => Ok(Object::Name(self.parse_name())),
            b'(' => Ok(Object::String(self.parse_string())),
            b'<' => {
                if d.get(self.pos + 1) == Some(&b'<') {
                    self.pos += 2;
                    Ok(Object::Dict(Arc::new(self.parse_dict_body(depth)?)))
                } else {
                    Ok(Object::String(Str::new(&self.parse_hex_string())))
                }
            }
            b'[' => {
                self.pos += 1;
                let mut v = Vec::new();
                loop {
                    self.skip_ws();
                    match d.get(self.pos) {
                        None => break,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        Some(b'>') | Some(b'}') | Some(b')') => {
                            // Garbage: skip it.
                            self.pos += 1;
                        }
                        _ => {
                            let save = self.pos;
                            match self.parse_object(depth + 1) {
                                Ok(o) => v.push(o),
                                Err(_) => {
                                    if self.pos == save {
                                        self.pos += 1;
                                    }
                                }
                            }
                            // Keywords like endobj inside a broken array terminate it.
                            if self.pos == save {
                                break;
                            }
                        }
                    }
                }
                Ok(Object::Array(Arc::new(v)))
            }
            b'{' | b'}' | b')' | b'>' | b']' => {
                self.pos += 1;
                Err(Error::Syntax("unexpected delimiter"))
            }
            _ => {
                let save = self.pos;
                let tok = self.token();
                if tok.is_empty() {
                    self.pos += 1;
                    return Err(Error::Syntax("bad token"));
                }
                match tok {
                    b"true" => return Ok(Object::Bool(true)),
                    b"false" => return Ok(Object::Bool(false)),
                    b"null" => return Ok(Object::Null),
                    _ => {}
                }
                match parse_num(tok) {
                    Some(Num::Int(n)) => {
                        // Possibly "n g R".
                        if n >= 0 && n <= u32::MAX as i64 {
                            let after = self.pos;
                            if let Some(g) = self.read_uint() {
                                if self.expect_keyword(b"R") && g <= u16::MAX as u64 {
                                    return Ok(Object::Ref(ObjRef::new(n as u32, g as u16)));
                                }
                            }
                            self.pos = after;
                        }
                        Ok(Object::Int(n))
                    }
                    Some(Num::Real(r)) => Ok(Object::Real(r)),
                    None => {
                        // A keyword (endobj, stream, R...). Rewind so callers can see it.
                        self.pos = save;
                        Err(Error::Syntax("unexpected keyword"))
                    }
                }
            }
        }
    }

    /// After `<<`. Consumes the closing `>>`.
    pub fn parse_dict_body(&mut self, depth: u32) -> Result<Dict> {
        let mut entries: Vec<(Name, Object)> = Vec::with_capacity(8);
        // Where the names of a big one are, to notice repeated ones.
        let mut places: crate::hash::HashMap<Name, usize> = Default::default();
        let d = self.data;
        loop {
            self.skip_ws();
            match d.get(self.pos) {
                None => break,
                Some(b'>') => {
                    self.pos += if d.get(self.pos + 1) == Some(&b'>') { 2 } else { 1 };
                    break;
                }
                Some(b'/') => {
                    let k = self.parse_name();
                    self.skip_ws();
                    // A key followed directly by >> or another key has a null value.
                    match d.get(self.pos) {
                        Some(b'>') | None => {
                            continue;
                        }
                        _ => {}
                    }
                    let save = self.pos;
                    match self.parse_object(depth + 1) {
                        Ok(v) => {
                            if !v.is_null() {
                                let old = if entries.len() < 32 {
                                    entries.iter().position(|(n, _)| *n == k)
                                } else {
                                    if places.is_empty() {
                                        places.extend(entries.iter().enumerate().map(|(i, (n, _))| (n.clone(), i)));
                                    }
                                    places.insert(k.clone(), entries.len())
                                };
                                if let Some(i) = old {
                                    entries[i].1 = v;
                                    if !places.is_empty() {
                                        places.insert(k, i);
                                    }
                                } else {
                                    entries.push((k, v));
                                }
                            }
                        }
                        Err(_) => {
                            if self.pos == save {
                                // Unknown keyword: probably "endobj"/"stream" of a broken dict.
                                let t = self.token();
                                if t == b"endobj" || t == b"stream" || t.is_empty() {
                                    self.pos = save;
                                    break;
                                }
                            }
                        }
                    }
                }
                Some(_) => {
                    let save = self.pos;
                    // Junk between entries; stop at keywords that end the object.
                    let t = self.token();
                    if t == b"endobj" || t == b"stream" {
                        self.pos = save;
                        break;
                    }
                    if self.pos == save {
                        self.pos += 1;
                    }
                }
            }
        }
        Ok(Dict::from_entries(entries))
    }
}

/// Find `needle` in `hay` starting at `from`.
#[inline]
pub fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() {
        return None;
    }
    memchr::memmem::find(&hay[from..], needle).map(|p| p + from)
}

/// Find the last occurrence of `needle` in `hay`.
#[inline]
pub fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::rfind(hay, needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(s: &str) -> Object {
        Parser::new(s.as_bytes(), 0).parse_object(0).unwrap()
    }

    #[test]
    fn numbers() {
        assert!(matches!(parse_num(b"42"), Some(Num::Int(42))));
        assert!(matches!(parse_num(b"-.5"), Some(Num::Real(v)) if v == -0.5));
        assert!(matches!(parse_num(b"--3"), Some(Num::Int(3))));
        assert!(matches!(parse_num(b"0.000002000000"), Some(Num::Real(v)) if v == 2e-6));
        assert!(matches!(parse_num(b"60000000000000000000.0"), Some(Num::Real(v)) if v == 6e19));
        assert!(matches!(parse_num(b"1.5.2"), Some(Num::Real(v)) if v == 1.5));
    }

    #[test]
    fn objects() {
        let o = obj("<< /Type /Page /Kids [1 0 R 2 0 R] /N 3 /S (a\\(b\\)) /H <4142> /Esc /A#42 >>");
        let d = o.as_dict().unwrap();
        assert!(d.is_type("Page"));
        assert_eq!(d.get("Kids").unwrap().as_array().unwrap()[1].as_ref(), Some(ObjRef::new(2, 0)));
        assert_eq!(d.get("S").unwrap().as_str_bytes(), Some(&b"a(b)"[..]));
        assert_eq!(d.get("H").unwrap().as_str_bytes(), Some(&b"AB"[..]));
        assert_eq!(d.name("Esc"), Some(&b"AB"[..]));
    }
}
