//! djvu FILE: what is in it.
//! djvu FILE PAGE OUT.ppm [WIDTH]: draw a page, at its own size without WIDTH.
//! djvu FILE PAGE text: its words with where they are.

use corpeti_core::djvu::{Document, Zone, ZoneKind};
use std::io::Write;

fn words(z: &Zone, text: &str) {
    if z.children.is_empty() || z.kind == ZoneKind::Word {
        println!("{:?} {:?} {:?}", z.kind, z.rect, text.get(z.text.clone()).unwrap_or("").trim_end());
    } else {
        z.children.iter().for_each(|c| words(c, text));
    }
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let d = Document::open(&a[0]).unwrap_or_else(|e| panic!("{e}"));
    let Some(page) = a.get(1).map(|p| p.parse::<usize>().expect("page") - 1) else {
        println!("{} pages", d.page_count());
        (0..d.page_count()).for_each(|p| println!("{:?}", d.info(p)));
        return d.outline().iter().for_each(|b| println!("{}{} -> {:?}", "  ".repeat(b.level), b.title, b.page.map(|p| p + 1)));
    };
    if a[2] == "text" {
        if let Some((text, z)) = d.text(page) {
            words(&z, &text);
        }
        return;
    }
    let t = std::time::Instant::now();
    let Some(p) = d.page(page) else { panic!("nothing to show") };
    let read = t.elapsed();
    let (w, h) = if p.info.turns % 2 == 1 { (p.info.h, p.info.w) } else { (p.info.w, p.info.h) };
    let (w, h) = a.get(3).map_or((w, h), |n| {
        let n = n.parse::<u32>().expect("width");
        (n, (h as f64 * n as f64 / w as f64).round().max(1.0) as u32)
    });
    let t = std::time::Instant::now();
    let px = p.draw((w, h), [0, 0, w, h], 0);
    eprintln!("{w}x{h}: read {:.1} ms, drawn {:.1} ms", read.as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3);
    let mut f = std::io::BufWriter::new(std::fs::File::create(&a[2]).expect("file"));
    write!(f, "P6\n{w} {h}\n255\n").expect("write");
    px.iter().for_each(|p| f.write_all(&p.to_be_bytes()[1..]).expect("write"));
}
