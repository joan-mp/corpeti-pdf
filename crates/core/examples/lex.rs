//! How fast content is read, on one thread: `lex FILE PAGE [TIMES]`.
//! All of the page's streams and the forms its resources name directly.
use corpeti_core::content::{ContentLexer, OpBatch};
use corpeti_core::document::Document;
use corpeti_core::object::{Object, Stream};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).unwrap();
    let page = doc.pages.page(&doc, a[2].parse::<usize>().unwrap() - 1).unwrap();
    let times: usize = a.get(3).map_or(5, |n| n.parse().unwrap());
    let mut text = Vec::new();
    let mut add = |s: &Stream| {
        std::io::Read::read_to_end(&mut doc.stream_reader(s).0, &mut text).ok();
        text.push(b'\n');
    };
    let is_form = |o: &Object| doc.resolve(o).as_stream().filter(|s| s.dict.name("Subtype") == Some(b"Form")).cloned();
    match page.dict.get("Contents").map(|c| doc.resolve(c)) {
        Some(Object::Array(c)) => c.iter().filter_map(|o| doc.resolve(o).as_stream().cloned()).for_each(|s| add(&s)),
        Some(o) => o.as_stream().into_iter().for_each(|s| add(s)),
        None => {}
    }
    if let Some(x) = page.resources.as_ref().and_then(|r| r.get("XObject")).map(|x| doc.resolve(x)) {
        x.as_dict().into_iter().flat_map(|d| d.iter()).filter_map(|(_, o)| is_form(o)).for_each(|s| add(&s));
    }
    let mut best = f64::MAX;
    let mut ops = 0;
    let mut b = OpBatch::default();
    for _ in 0..times {
        let mut lex = ContentLexer::from_bytes(text.clone());
        let t = std::time::Instant::now();
        ops = 0;
        while !b.fill(&mut lex) {
            ops += b.len();
        }
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!("{:.1} MB, {ops} operators (a path is one): {:.1} ms, {:.0} MB/s", text.len() as f64 / 1e6, best * 1e3, text.len() as f64 / best / 1e6);
}
