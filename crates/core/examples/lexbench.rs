//! Measure content-stream decode + lex throughput for one page.
use corpeti_core::content::ContentLexer;
use corpeti_core::document::Document;
use corpeti_core::object::Object;
use std::io::Read;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).expect("open");
    let page = doc.pages.page(&doc, a.get(2).map(|s| s.parse::<usize>().unwrap() - 1).unwrap_or(0)).expect("page");
    let contents = doc.resolve(page.dict.get("Contents").unwrap());
    let streams: Vec<_> = match &contents {
        Object::Stream(s) => vec![s.clone()],
        Object::Array(v) => v.iter().filter_map(|o| doc.resolve(o).as_stream().cloned()).collect(),
        _ => vec![],
    };
    // Decode only.
    let t = std::time::Instant::now();
    let mut total = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    for s in &streams {
        let (mut r, _) = doc.stream_reader(s);
        loop {
            let n = r.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            total += n as u64;
        }
    }
    let dt = t.elapsed().as_secs_f64();
    println!("decode: {} MB in {:.3} s", total >> 20, dt);
    // Decode + lex.
    let t = std::time::Instant::now();
    let mut ops = 0u64;
    let mut args = Vec::new();
    let mut opb = [0u8; 16];
    for s in &streams {
        let (r, _) = doc.stream_reader(s);
        let mut lex = ContentLexer::new(r);
        while lex.next(&mut args, &mut opb).is_some() {
            ops += 1;
        }
    }
    let dt2 = t.elapsed().as_secs_f64();
    println!("decode+lex: {} ops in {:.3} s (lex alone ~{:.3} s, {:.0} MB/s)", ops, dt2, dt2 - dt, total as f64 / 1e6 / (dt2 - dt));
}
