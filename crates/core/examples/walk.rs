//! Memory while going through the pages: `walk FILE PAGES [SIZE]`, drawn if there is one.
use corpeti_core::{document::Document, render::Renderer};
#[global_allocator]
static ALLOC: corpeti_core::alloc::Large = corpeti_core::alloc::Large;
fn rss() -> usize {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    s.lines().find(|l| l.starts_with("RssAnon")).and_then(|l| l.split_whitespace().nth(1)).unwrap().parse::<usize>().unwrap() / 1024
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = Document::open(&a[1]).unwrap();
    let n = a[2].parse::<usize>().unwrap().min(doc.pages.count());
    let size = a.get(3).map_or(0, |s| s.parse().unwrap());
    let r = (size > 0).then(|| Renderer::new(doc.clone()));
    let t = std::time::Instant::now();
    for i in 0..n {
        if let Ok(p) = doc.pages.page(&doc, i) {
            if let Some(r) = &r {
                std::hint::black_box(r.render(&p, size, size, &Default::default()));
            }
        }
        if (i + 1) % (n / 8).max(1) == 0 {
            let held = r.as_ref().map(|r| r.held().map(|b| b >> 20));
            println!("{} pages: {} MB, {:.1} s; groups, images, glyphs: {held:?} MB", i + 1, rss(), t.elapsed().as_secs_f64());
        }
    }
}
