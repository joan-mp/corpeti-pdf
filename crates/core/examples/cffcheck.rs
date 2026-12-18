//! cffcheck FILE...: compare our CFF outlines against ttf-parser for every font.
use corpeti_core::font::Font;
use corpeti_core::{Document, ObjRef, Object};

fn main() {
    for path in std::env::args().skip(1) {
        let Ok(doc) = Document::open(&path) else { continue };
        let max = doc.max_object_number();
        for num in 1..max {
            let o = doc.get(ObjRef { num, gen: 0 });
            let Object::Dict(d) = o else { continue };
            if !d.is_type("Font") || d.name("Subtype") == Some(b"Type0") || d.name("Subtype") == Some(b"Type3") {
                // Composite: check the descendant.
                if d.name("Subtype") != Some(b"Type0") { continue; }
            }
            let Some(f) = Font::load(&doc, &d) else { continue };
            if let Some((n, eq, diff, ours, theirs)) = f.cff_selfcheck() {
                println!("{:60} {:5} glyphs  eq {eq} diff {diff} only-ours {ours} only-theirs {theirs}  [{}]", f.name, n, path.rsplit('/').next().unwrap());
            }
        }
    }
}
