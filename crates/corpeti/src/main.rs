use corpeti_core::Document;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("info") => {
            for path in &args[2..] {
                let t = Instant::now();
                match Document::open(path) {
                    Ok(doc) => {
                        let open = t.elapsed();
                        let n = doc.pages.count();
                        let t2 = Instant::now();
                        let first = doc.pages.page(&doc, 0).map(|p| p.size());
                        let last = doc.pages.page(&doc, n.saturating_sub(1)).map(|p| p.size());
                        println!(
                            "{path}: {n} pages, open {:.3} ms, first {:?}, last {:?} ({:.3} ms){}",
                            open.as_secs_f64() * 1e3,
                            first.ok(),
                            last.ok(),
                            t2.elapsed().as_secs_f64() * 1e3,
                            if doc.is_encrypted() { " [encrypted]" } else { "" }
                        );
                    }
                    Err(e) => println!("{path}: ERROR {e}"),
                }
            }
        }
        Some("bench-inflate") => {
            // Inflate every FlateDecode stream reachable from the xref, two ways.
            let doc = Document::open(&args[2]).unwrap();
            let max = doc.max_object_number();
            let mut raws: Vec<Vec<u8>> = Vec::new();
            for n in 1..max {
                if let Some(corpeti_core::xref::Entry::Offset { offset, .. }) = doc.xref_entry(n) {
                    if let Ok(corpeti_core::Object::Stream(s)) = doc.parse_indirect_at(offset as usize, n) {
                        raws.push(doc.stream_raw(&s).to_vec());
                    }
                }
                if raws.len() > 2000 { break; }
            }
            let total_in: usize = raws.iter().map(|r| r.len()).sum();
            let t = Instant::now();
            let mut out1 = 0;
            for r in &raws { let mut v = Vec::new(); use std::io::Read; let _ = corpeti_core::filters::FlateReader::new(&r[..]).read_to_end(&mut v); out1 += v.len(); }
            let a = t.elapsed().as_secs_f64();
            let t = Instant::now();
            let mut out2 = 0;
            for r in &raws { out2 += corpeti_core::filters::inflate_all(r, 0).len(); }
            let b = t.elapsed().as_secs_f64();
            println!("{} streams, {} MB in, reader {} MB {:.1} MB/s, oneshot {} MB {:.1} MB/s", raws.len(), total_in>>20, out1>>20, out1 as f64/a/1e6, out2>>20, out2 as f64/b/1e6);
        }
        _ => eprintln!("usage: corpeti info FILE..."),
    }
}
