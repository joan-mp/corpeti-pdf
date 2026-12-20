//! Whether pages look the same however many were drawn before them:
//! `same SIZE PAGES FILE...` draws the first pages of each file with one
//! document, twice over, and each with one that was just opened.
use corpeti_core::{document::Document, render::Renderer};
#[global_allocator]
static ALLOC: corpeti_core::alloc::Large = corpeti_core::alloc::Large;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (size, most): (u32, usize) = (a[0].parse().unwrap(), a[1].parse().unwrap());
    let (mut pages, mut wrong) = (0, 0);
    for f in &a[2..] {
        let Ok(doc) = Document::open(f) else { continue };
        let r = Renderer::new(doc.clone());
        let n = doc.pages.count().min(most);
        let draw = |r: &Renderer, i: usize| r.render(&r.doc.pages.page(&r.doc, i).ok()?, size, size, &Default::default()).map(|p| p.pixmap.data().to_vec());
        let alone: Vec<_> = (0..n).map(|i| draw(&Renderer::new(Document::open(f).unwrap()), i)).collect();
        for turn in 0..2 {
            for i in 0..n {
                if draw(&r, i) != alone[i] {
                    println!("{f} page {} differs, turn {turn}", i + 1);
                    wrong += 1;
                }
            }
        }
        pages += n;
    }
    println!("{pages} pages, {wrong} wrong");
}
