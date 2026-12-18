//! fontdump FILE OBJNUM [CODES...]: describe how a font maps codes to glyphs.
use corpeti_core::font::Font;
use corpeti_core::{Document, ObjRef};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).unwrap();
    let num: u32 = a[2].parse().unwrap();
    let o = doc.get(ObjRef { num, gen: 0 });
    let f = Font::load(&doc, o.as_dict().unwrap()).expect("font");
    println!("{} kind {:?}", f.name, f.kind);
    let codes: Vec<usize> = if a.len() > 3 { a[3..].iter().map(|c| c.parse().unwrap()).collect() } else { (32..127).collect() };
    for c in codes {
        println!("{}", f.describe_code(c));
    }
}
