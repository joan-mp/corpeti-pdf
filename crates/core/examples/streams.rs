//! The streams a page is made of, packed and not: `streams FILE PAGE`.
use corpeti_core::{document::Document, object::Object};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).unwrap();
    let page = doc.pages.page(&doc, a[2].parse::<usize>().unwrap() - 1).unwrap();
    let c = page.dict.get("Contents").map(|c| doc.resolve(c));
    let all = match &c {
        Some(Object::Array(c)) => c.iter().map(|o| doc.resolve(o)).collect(),
        Some(o) => vec![o.clone()],
        None => vec![],
    };
    for s in all.iter().filter_map(|o| o.as_stream()) {
        let t = std::time::Instant::now();
        let n = std::io::copy(&mut doc.stream_reader(s).0, &mut std::io::sink()).unwrap_or(0);
        print!("{:.2}->{:.2} MB {:.1} ms; ", doc.stream_raw(s).len() as f64 / 1e6, n as f64 / 1e6, t.elapsed().as_secs_f64() * 1e3);
    }
    println!();
}
