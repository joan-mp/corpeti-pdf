//! Content of a page, decoded: `dump FILE PAGE`.
use corpeti_core::{document::Document, object::{Object, Stream}};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).unwrap();
    let page = doc.pages.page(&doc, a[2].parse::<usize>().unwrap() - 1).unwrap();
    let add = |s: &Stream| drop(std::io::copy(&mut doc.stream_reader(s).0, &mut std::io::stdout()));
    match page.dict.get("Contents").map(|c| doc.resolve(c)) {
        Some(Object::Array(c)) => c.iter().filter_map(|o| doc.resolve(o).as_stream().cloned()).for_each(|s| add(&s)),
        Some(o) => o.as_stream().into_iter().for_each(|s| add(s)),
        None => {}
    }
}
