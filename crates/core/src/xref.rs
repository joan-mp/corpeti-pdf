//! Cross-reference index. Nothing is expanded at open time: classic tables are
//! indexed by subsection (an entry is located arithmetically, O(1)), xref
//! streams keep their decoded bytes and are binary-searched by subsection.

use crate::object::{Dict, Object};
use crate::parse::{find, is_ws, Parser};
use crate::hash::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Free,
    Offset { offset: u64, gen: u16 },
    InStream { stream: u32, index: u32 },
}

#[derive(Debug)]
pub struct TableSub {
    pub first: u32,
    pub count: u32,
    pub offset: u64,
    pub stride: u32,
}

#[derive(Debug)]
pub struct StreamSub {
    pub first: u32,
    pub count: u32,
    pub data_off: usize,
}

pub enum Section {
    Table(Vec<TableSub>),
    Stream { w: [usize; 3], subs: Vec<StreamSub>, data: Arc<Vec<u8>> },
    Map(HashMap<u32, Entry>),
}

#[derive(Default)]
pub struct Xref {
    /// Newest first.
    pub sections: Vec<Section>,
}

impl Xref {
    pub fn get(&self, file: &[u8], num: u32) -> Option<Entry> {
        for s in &self.sections {
            if let Some(e) = section_get(s, file, num) {
                return Some(e);
            }
        }
        None
    }

    /// Single-section xref stream metadata for parallel scanning.
    pub fn single_stream(&self) -> Option<([usize; 3], &[StreamSub], &[u8])> {
        if self.sections.len() == 1 {
            if let Section::Stream { w, subs, data } = &self.sections[0] {
                return Some((*w, subs, data));
            }
        }
        None
    }

    #[inline(always)]
    pub fn decode_entry(w: &[usize; 3], e: &[u8]) -> Entry {
        decode_stream_entry(w, e)
    }

    /// Visit the live entry of every object number below `max`, newest
    /// revision winning. Linear in the number of entries.
    pub fn for_each_live(&self, file: &[u8], max: u32, mut f: impl FnMut(u32, Entry)) {
        if self.sections.len() == 1 {
            if let Section::Stream { w, subs, data } = &self.sections[0] {
                let esize = w[0] + w[1] + w[2];
                for t in subs {
                    for i in 0..t.count {
                        let num = t.first + i;
                        if num >= max {
                            break;
                        }
                        let p = t.data_off + i as usize * esize;
                        if p + esize > data.len() {
                            break;
                        }
                        f(num, decode_stream_entry(w, &data[p..p + esize]));
                    }
                }
                return;
            }
        }
        for num in 1..max {
            if let Some(e) = self.get(file, num) {
                f(num, e);
            }
        }
    }

    /// Fold contiguous runs of small sections (incremental updates) into one
    /// map each, newest entry winning, so lookups don't scan thousands of
    /// sections. Large sections are left as they are (enumerating them would
    /// cost more than it saves).
    pub fn compact(&mut self, file: &[u8]) {
        const SMALL: u64 = 4096;
        if self.sections.len() <= 8 {
            return;
        }
        let size = |s: &Section| -> u64 {
            match s {
                Section::Table(subs) => subs.iter().map(|t| t.count as u64).sum(),
                Section::Stream { subs, .. } => subs.iter().map(|t| t.count as u64).sum(),
                Section::Map(h) => h.len() as u64,
            }
        };
        let old = std::mem::take(&mut self.sections);
        let mut run: Option<HashMap<u32, Entry>> = None;
        for sec in old {
            if size(&sec) <= SMALL {
                let m = run.get_or_insert_with(HashMap::default);
                let mut add = |num: u32, e: Entry| {
                    m.entry(num).or_insert(e);
                };
                match &sec {
                    Section::Table(subs) => {
                        for t in subs {
                            for i in 0..t.count {
                                let off = t.offset + i as u64 * t.stride as u64;
                                if let Some(e) = parse_table_entry(file, off as usize) {
                                    add(t.first + i, e);
                                }
                            }
                        }
                    }
                    Section::Stream { w, subs, data } => {
                        let esize = w[0] + w[1] + w[2];
                        for t in subs {
                            for i in 0..t.count {
                                let p = t.data_off + i as usize * esize;
                                if p + esize > data.len() {
                                    break;
                                }
                                add(t.first + i, decode_stream_entry(w, &data[p..p + esize]));
                            }
                        }
                    }
                    Section::Map(h) => {
                        for (&k, &v) in h {
                            add(k, v);
                        }
                    }
                }
            } else {
                if let Some(m) = run.take() {
                    self.sections.push(Section::Map(m));
                }
                self.sections.push(sec);
            }
        }
        if let Some(m) = run.take() {
            self.sections.push(Section::Map(m));
        }
    }

    /// Upper bound of object numbers.
    pub fn max_num(&self) -> u32 {
        let mut m = 0;
        for s in &self.sections {
            match s {
                Section::Table(subs) => {
                    for t in subs {
                        m = m.max(t.first.saturating_add(t.count));
                    }
                }
                Section::Stream { subs, .. } => {
                    for t in subs {
                        m = m.max(t.first.saturating_add(t.count));
                    }
                }
                Section::Map(h) => {
                    if let Some(&k) = h.keys().max() {
                        m = m.max(k + 1);
                    }
                }
            }
        }
        m
    }
}

fn section_get(s: &Section, file: &[u8], num: u32) -> Option<Entry> {
    match s {
        Section::Table(subs) => {
            let i = subs.partition_point(|t| t.first <= num);
            // Subsections may overlap in broken files: check candidates backwards.
            for t in subs[..i].iter().rev() {
                if num < t.first + t.count {
                    let off = t.offset + (num - t.first) as u64 * t.stride as u64;
                    return parse_table_entry(file, off as usize);
                }
            }
            None
        }
        Section::Stream { w, subs, data } => {
            let i = subs.partition_point(|t| t.first <= num);
            for t in subs[..i].iter().rev() {
                if num < t.first + t.count {
                    let esize = w[0] + w[1] + w[2];
                    let p = t.data_off + (num - t.first) as usize * esize;
                    if p + esize > data.len() {
                        return None;
                    }
                    return Some(decode_stream_entry(w, &data[p..p + esize]));
                }
            }
            None
        }
        Section::Map(h) => h.get(&num).copied(),
    }
}

#[inline(always)]
fn read_be(e: &[u8], p: usize, n: usize) -> u64 {
    match n {
        0 => 0,
        1 => e[p] as u64,
        2 => u16::from_be_bytes([e[p], e[p + 1]]) as u64,
        3 => ((e[p] as u64) << 16) | ((e[p + 1] as u64) << 8) | e[p + 2] as u64,
        4 => u32::from_be_bytes([e[p], e[p + 1], e[p + 2], e[p + 3]]) as u64,
        5 => ((e[p] as u64) << 32) | u32::from_be_bytes([e[p + 1], e[p + 2], e[p + 3], e[p + 4]]) as u64,
        6 => ((u16::from_be_bytes([e[p], e[p + 1]]) as u64) << 32) | u32::from_be_bytes([e[p + 2], e[p + 3], e[p + 4], e[p + 5]]) as u64,
        _ => e[p..p + n].iter().fold(0u64, |a, &b| a << 8 | b as u64),
    }
}

#[inline(always)]
fn decode_stream_entry(w: &[usize; 3], e: &[u8]) -> Entry {
    let ty = if w[0] == 0 { 1 } else { read_be(e, 0, w[0]) };
    let f1 = read_be(e, w[0], w[1]);
    let f2 = read_be(e, w[0] + w[1], w[2]);
    match ty {
        0 => Entry::Free,
        1 => Entry::Offset { offset: f1, gen: f2 as u16 },
        2 => Entry::InStream { stream: f1 as u32, index: f2 as u32 },
        _ => Entry::Free,
    }
}

/// Parse one 20-byte "oooooooooo ggggg n" entry, leniently.
fn parse_table_entry(file: &[u8], off: usize) -> Option<Entry> {
    let mut p = Parser::new(file, off);
    let o = p.read_uint()?;
    let g = p.read_uint()?;
    let t = p.token();
    match t.first() {
        Some(b'n') => {
            if o == 0 {
                Some(Entry::Free)
            } else {
                Some(Entry::Offset { offset: o, gen: g.min(u16::MAX as u64) as u16 })
            }
        }
        Some(b'f') => Some(Entry::Free),
        _ => None,
    }
}

/// Parse a classic `xref` section starting at `pos` (pointing at "xref").
/// Returns the subsections and the trailer dictionary.
pub fn parse_table(file: &[u8], pos: usize) -> Option<(Vec<TableSub>, Dict)> {
    let mut p = Parser::new(file, pos);
    if !p.expect_keyword(b"xref") {
        return None;
    }
    let mut subs = Vec::new();
    loop {
        p.skip_ws();
        let save = p.pos;
        if p.expect_keyword(b"trailer") {
            break;
        }
        p.pos = save;
        let (Some(first), Some(count)) = (p.read_uint(), p.read_uint()) else {
            // The entries are not where they should be: scan the file instead.
            if subs.last().is_some_and(|t: &TableSub| t.count > 0 && parse_table_entry(file, t.offset as usize + (t.count as usize - 1) * t.stride as usize).is_none()) {
                return None;
            }
            // Missing "trailer" keyword: try to find it.
            let t = find(file, b"trailer", save)?;
            p.pos = t + 7;
            break;
        };
        // Skip to the first entry.
        while p.pos < file.len() && is_ws(file[p.pos]) {
            p.pos += 1;
        }
        let start = p.pos;
        let stride = detect_stride(file, start);
        // As many as there is room for, whatever it says.
        let count = count.min((file.len() - start) as u64 / stride.max(1) as u64 + 1);
        subs.push(TableSub { first: first as u32, count: count as u32, offset: start as u64, stride });
        p.pos = start + count as usize * stride as usize;
        if p.pos > file.len() {
            break;
        }
    }
    subs.sort_by_key(|t| t.first);
    p.skip_ws();
    if !(p.peek() == Some(b'<')) {
        return Some((subs, Dict::new()));
    }
    let trailer = match p.parse_object(0) {
        Ok(Object::Dict(d)) => (*d).clone(),
        _ => Dict::new(),
    };
    Some((subs, trailer))
}

/// Entries should be 20 bytes, but some writers emit 19 or 21.
fn detect_stride(file: &[u8], start: usize) -> u32 {
    // Entry: 10 digits, space, 5 digits, space, n|f, then EOL padding.
    let mut q = start;
    let mut fields = 0;
    while q < file.len() && fields < 3 {
        while q < file.len() && file[q] == b' ' {
            q += 1;
        }
        let s = q;
        while q < file.len() && !is_ws(file[q]) {
            q += 1;
        }
        if q > s {
            fields += 1;
        } else {
            break;
        }
    }
    while q < file.len() && is_ws(file[q]) && q - start < 22 {
        q += 1;
    }
    let s = (q - start) as u32;
    if (19..=21).contains(&s) {
        s
    } else {
        20
    }
}
