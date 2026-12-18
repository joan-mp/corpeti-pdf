//! Measures how quickly a render stops after cancellation.
//! usage: canceltest <pdf> <page> <cancel-after-ms>
use corpeti_core::render::{Cancel, Renderer};
use corpeti_core::Document;
use std::time::{Duration, Instant};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).expect("open");
    let pn: usize = a[2].parse().unwrap();
    let after: u64 = a[3].parse().unwrap();
    let page = doc.pages.page(&doc, pn - 1).expect("page");
    let r = Renderer::new(doc.clone());
    let cancel = Cancel::default();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(after));
        c2.set();
    });
    let t = Instant::now();
    let out = r.render(&page, 1000, 1000, &cancel);
    let s = t.elapsed().as_secs_f64() * 1000.0;
    println!("returned after {s:.1} ms (cancel at {after} ms), image: {}", out.is_some());
}
