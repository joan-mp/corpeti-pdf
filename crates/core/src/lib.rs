//! Corpeti: a PDF engine built for constant-time open and minimal work per frame.

pub mod crypt;
pub mod document;
pub mod error;
pub mod filters;
pub mod geom;
pub mod object;
pub mod pages;
pub mod parse;
pub mod xref;

pub use document::Document;
pub use error::{Error, Result};
pub use geom::{Matrix, Rect};
pub use object::{Dict, Name, ObjRef, Object, Stream};
pub use pages::Page;

/// Phase timing to stderr when CORPETI_TRACE is set.
pub fn trace(what: &str, t: std::time::Instant) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("CORPETI_TRACE").is_some()) {
        eprintln!("[trace] {what}: {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
    }
}
