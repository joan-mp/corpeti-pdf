//! PDF object model. Cheap to clone: containers are reference counted and short
//! names live inline, so parsing millions of small dictionaries does not hammer
//! the allocator.

use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ObjRef {
    pub num: u32,
    pub gen: u16,
}

impl ObjRef {
    pub fn new(num: u32, gen: u16) -> Self {
        ObjRef { num, gen }
    }
}

const INLINE: usize = 22;

/// Strings are stored like names: most of those in content are short.
pub type Str = Name;

/// A PDF name without the leading slash. Names up to 22 bytes are stored inline.
#[derive(Clone)]
pub enum Name {
    Inline { len: u8, buf: [u8; INLINE] },
    Heap(Arc<[u8]>),
}

impl Name {
    #[inline]
    pub fn new(b: &[u8]) -> Self {
        if b.len() <= INLINE {
            let mut buf = [0u8; INLINE];
            buf[..b.len()].copy_from_slice(b);
            Name::Inline { len: b.len() as u8, buf }
        } else {
            Name::Heap(Arc::from(b))
        }
    }
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Name::Inline { len, buf } => &buf[..*len as usize],
            Name::Heap(h) => h,
        }
    }
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

impl PartialEq for Name {
    #[inline]
    fn eq(&self, o: &Self) -> bool {
        self.as_bytes() == o.as_bytes()
    }
}
impl Eq for Name {}
impl std::hash::Hash for Name {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.as_bytes().hash(h)
    }
}
impl PartialEq<[u8]> for Name {
    fn eq(&self, o: &[u8]) -> bool {
        self.as_bytes() == o
    }
}
impl PartialEq<&[u8]> for Name {
    fn eq(&self, o: &&[u8]) -> bool {
        self.as_bytes() == *o
    }
}
impl PartialEq<&str> for Name {
    fn eq(&self, o: &&str) -> bool {
        self.as_bytes() == o.as_bytes()
    }
}
impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "/{}", String::from_utf8_lossy(self.as_bytes()))
    }
}

#[derive(Clone, Default)]
pub struct Dict {
    entries: Vec<(Name, Object)>,
    /// Entries by hash of their names, made at the first search of a big one.
    index: std::sync::OnceLock<Box<[(u32, u32)]>>,
}

/// Entries from which an index pays.
const INDEXED: usize = 24;

fn hash_name(k: &[u8]) -> u32 {
    let h = k.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    (h ^ (h >> 32)) as u32
}

impl Dict {
    pub fn new() -> Self {
        Dict::default()
    }
    pub fn from_entries(entries: Vec<(Name, Object)>) -> Self {
        Dict { entries, index: Default::default() }
    }
    /// Add an entry without looking for another of its name: the first counts.
    pub fn push(&mut self, k: Name, v: Object) {
        self.index.take();
        self.entries.push((k, v));
    }
    pub fn retain(&mut self, mut keep: impl FnMut(&Name) -> bool) {
        self.index.take();
        self.entries.retain(|(k, _)| keep(k));
    }
    #[inline]
    pub fn get(&self, key: &str) -> Option<&Object> {
        let k = key.as_bytes();
        if self.entries.len() >= INDEXED {
            let index = self.index.get_or_init(|| {
                let mut v: Box<[(u32, u32)]> = self.entries.iter().enumerate().map(|(i, (n, _))| (hash_name(n.as_bytes()), i as u32)).collect();
                v.sort_unstable();
                v
            });
            let h = hash_name(k);
            let same = index[index.partition_point(|e| e.0 < h)..].iter().take_while(|e| e.0 == h);
            return same.map(|e| &self.entries[e.1 as usize]).find(|(n, _)| n.as_bytes() == k).map(|(_, v)| v);
        }
        self.entries.iter().find(|(n, _)| n.as_bytes() == k).map(|(_, v)| v)
    }
    pub fn get2(&self, a: &str, b: &str) -> Option<&Object> {
        self.get(a).or_else(|| self.get(b))
    }
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    pub fn insert(&mut self, key: &str, v: Object) {
        let k = key.as_bytes();
        if let Some(e) = self.entries.iter_mut().find(|(n, _)| n.as_bytes() == k) {
            e.1 = v;
        } else {
            self.push(Name::new(k), v);
        }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&Name, &Object)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }
    /// `/Type` (or another name-valued key) as bytes.
    pub fn name(&self, key: &str) -> Option<&[u8]> {
        self.get(key).and_then(|o| o.as_name())
    }
    pub fn is_type(&self, t: &str) -> bool {
        self.name("Type") == Some(t.as_bytes())
    }
}

impl fmt::Debug for Dict {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("<<")?;
        for (k, v) in &self.entries {
            write!(f, " {:?} {:?}", k, v)?;
        }
        f.write_str(" >>")
    }
}

#[derive(Clone, Debug)]
pub enum StreamData {
    /// Raw (still filtered, possibly encrypted) bytes at `[offset, offset+len)` of the file.
    File { offset: u64, len: u64 },
    /// Already materialized raw bytes (inline images, repaired streams...).
    Owned(Arc<[u8]>),
}

#[derive(Clone, Debug)]
pub struct Stream {
    pub dict: Dict,
    pub data: StreamData,
    /// The indirect object this stream came from: needed to decrypt it.
    pub id: Option<ObjRef>,
}

#[derive(Clone, Default)]
pub enum Object {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    String(Str),
    Name(Name),
    Array(Arc<Vec<Object>>),
    Dict(Arc<Dict>),
    Stream(Arc<Stream>),
    Ref(ObjRef),
}

impl Object {
    /// About how many bytes it takes, with all that is in it.
    pub fn memory(&self) -> usize {
        let dict = |d: &Dict| d.entries.iter().map(|(_, o)| size_of::<Name>() + o.memory()).sum::<usize>();
        size_of::<Object>()
            + match self {
                Object::String(s) => s.as_bytes().len(),
                Object::Array(a) => a.iter().map(|o| o.memory()).sum(),
                Object::Dict(d) => size_of::<Dict>() + dict(d),
                Object::Stream(s) => size_of::<Stream>() + dict(&s.dict) + if let StreamData::Owned(b) = &s.data { b.len() } else { 0 },
                _ => 0,
            }
    }

    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Object::Int(i) => Some(i as f64),
            Object::Real(r) => Some(r),
            _ => None,
        }
    }
    #[inline]
    pub fn as_f32(&self) -> Option<f32> {
        self.as_f64().map(|v| v as f32)
    }
    #[inline]
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Object::Int(i) => Some(i),
            Object::Real(r) if r.is_finite() => Some(r as i64),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Object::Bool(b) => Some(b),
            _ => None,
        }
    }
    #[inline]
    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Object::Name(n) => Some(n.as_bytes()),
            _ => None,
        }
    }
    pub fn as_str_bytes(&self) -> Option<&[u8]> {
        match self {
            Object::String(s) => Some(s.as_bytes()),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Object]> {
        match self {
            Object::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Object::Dict(d) => Some(d),
            Object::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }
    pub fn as_stream(&self) -> Option<&Arc<Stream>> {
        match self {
            Object::Stream(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_ref(&self) -> Option<ObjRef> {
        match self {
            Object::Ref(r) => Some(*r),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Object::Null)
    }
    pub fn name(n: &str) -> Object {
        Object::Name(Name::new(n.as_bytes()))
    }
    /// Numbers of an array, e.g. a /MediaBox.
    pub fn f64_array(&self) -> Option<Vec<f64>> {
        let a = self.as_array()?;
        a.iter().map(|o| o.as_f64()).collect()
    }
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Object::Null => f.write_str("null"),
            Object::Bool(b) => write!(f, "{b}"),
            Object::Int(i) => write!(f, "{i}"),
            Object::Real(r) => write!(f, "{r}"),
            Object::String(s) => write!(f, "({})", String::from_utf8_lossy(s.as_bytes())),
            Object::Name(n) => write!(f, "{n:?}"),
            Object::Array(a) => {
                f.write_str("[")?;
                for (i, o) in a.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{o:?}")?;
                }
                f.write_str("]")
            }
            Object::Dict(d) => write!(f, "{d:?}"),
            Object::Stream(s) => write!(f, "{:?} stream", s.dict),
            Object::Ref(r) => write!(f, "{} {} R", r.num, r.gen),
        }
    }
}

#[cfg(test)]
mod dict_tests {
    use super::*;

    #[test]
    fn big_dictionaries_give_the_first_of_a_name() {
        let mut d = Dict::new();
        for i in 0..500 {
            d.push(Name::new(format!("K{}", i % 400).as_bytes()), Object::Int(i));
        }
        assert!((0..400).all(|i| d.get(&format!("K{i}")).and_then(|o| o.as_i64()) == Some(i)));
        assert!(d.get("K400").is_none());
        d.insert("K3", Object::Int(-1));
        d.insert("New", Object::Int(7));
        assert_eq!((d.get("K3").unwrap().as_i64(), d.get("New").unwrap().as_i64()), (Some(-1), Some(7)));
        d.retain(|k| k.as_bytes() != b"K3");
        assert!(d.get("K3").is_none() && d.len() == 499);
    }
}
