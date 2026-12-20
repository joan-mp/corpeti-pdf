use corpeti_core::render::{Cancel, Renderer};
use corpeti_core::Document;
use std::io::Write;
use std::time::Instant;

/// Pixel size with the long side at `side` (same rounding as the arena).
fn fit(w: f64, h: f64, side: u32) -> (u32, u32) {
    let s = side as f64;
    let (a, b) = if w >= h { (side, (s * h / w + 0.5) as u32) } else { ((s * w / h + 0.5) as u32, side) };
    (a.max(1), b.max(1))
}

fn write_ppm(path: &str, pm: &tiny_skia::Pixmap) -> std::io::Result<()> {
    let mut out = Vec::with_capacity(pm.width() as usize * pm.height() as usize * 3 + 32);
    write!(out, "P6\n{} {}\n255\n", pm.width(), pm.height())?;
    for px in pm.data().chunks_exact(4) {
        // Page background is opaque white, so pixels are opaque.
        out.extend_from_slice(&px[..3]);
    }
    std::fs::write(path, out)
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Arena adapter: FILE SIDE PREFIX PAGE... -> JSON lines + PREFIX_pN.ppm
fn arena(args: &[String]) {
    let (file, side, prefix) = (&args[0], args[1].parse::<u32>().unwrap_or(1000), &args[2]);
    let pages: Vec<i64> = args[3..].iter().filter_map(|a| a.parse().ok()).collect();
    let mut so = std::io::stdout().lock();
    let _ = writeln!(so, "{{\"paso\":\"motor\",\"nombre\":\"Corpeti\",\"version\":{}}}", json_str(env!("CARGO_PKG_VERSION")));
    let _ = so.flush();
    let t = Instant::now();
    let doc = match Document::open(file) {
        Ok(d) => d,
        Err(e) => {
            let _ = writeln!(so, "{{\"paso\":\"abrir\",\"error\":{}}}", json_str(&e.to_string()));
            return;
        }
    };
    let n = doc.pages.count();
    let _ = writeln!(so, "{{\"paso\":\"abrir\",\"s\":{:.6},\"paginas\":{}}}", t.elapsed().as_secs_f64(), n);
    let _ = so.flush();
    let r = Renderer::new(doc.clone());
    let cancel = Cancel::default();
    for pn in pages {
        let t = Instant::now();
        if pn < 1 || pn as usize > n {
            let _ = writeln!(so, "{{\"paso\":\"pagina\",\"n\":{pn},\"error\":\"no existe la pagina\"}}");
            let _ = so.flush();
            continue;
        }
        let page = match doc.pages.page(&doc, pn as usize - 1) {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(so, "{{\"paso\":\"pagina\",\"n\":{pn},\"error\":{}}}", json_str(&e.to_string()));
                let _ = so.flush();
                continue;
            }
        };
        let (wpt, hpt) = page.size();
        let (wpx, hpx) = fit(wpt, hpt, side);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.render(&page, wpx, hpx, &cancel)));
        let s = t.elapsed().as_secs_f64();
        match res {
            Ok(Some(img)) => {
                let _ = writeln!(so, "{{\"paso\":\"pagina\",\"n\":{pn},\"s\":{s:.6},\"pt\":[{wpt:.3},{hpt:.3}],\"px\":[{wpx},{hpx}]}}");
                let _ = so.flush();
                let _ = write_ppm(&format!("{prefix}_p{pn}.ppm"), &img.pixmap);
            }
            Ok(None) => {
                let _ = writeln!(so, "{{\"paso\":\"pagina\",\"n\":{pn},\"error\":\"render failed\"}}");
            }
            Err(_) => {
                let _ = writeln!(so, "{{\"paso\":\"pagina\",\"n\":{pn},\"error\":\"panic\"}}");
            }
        }
        let _ = so.flush();
    }
}

#[global_allocator]
static ALLOC: corpeti_core::alloc::Large = corpeti_core::alloc::Large;

fn main() {
    corpeti_core::alloc::start();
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
        Some("bench-jpeg") => {
            // Every JPEG as such in the file, by our decoder and the library,
            // at full size or EIGHTHS/8 of it.
            use corpeti_core::{filters::Filter, jpeg};
            let doc = Document::open(&args[2]).unwrap();
            let eighths: usize = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(8);
            let (mut n, mut own, mut off, mut worst, mut bytes, mut times) = (0, 0, 0, 0, 0, [0.0; 2]);
            for i in 1..doc.max_object_number() {
                let Some(corpeti_core::xref::Entry::Offset { offset, .. }) = doc.xref_entry(i) else { continue };
                let Ok(corpeti_core::Object::Stream(s)) = doc.parse_indirect_at(offset as usize, i) else { continue };
                let chain = doc.filter_chain(&s.dict);
                if chain.len() != 1 || chain[0].filter != Filter::Dct {
                    continue;
                }
                let data = doc.stream_raw(&s);
                let Some((w, h, _)) = jpeg::way(&data, None).and_then(|w| jpeg::decode(&data, w)) else { continue };
                n += 1;
                let max = (eighths < 8).then(|| ((w * eighths).div_ceil(8) as u32, (h * eighths).div_ceil(8) as u32));
                let mut best = [f64::MAX; 2];
                let (mut a, mut b) = (None, None);
                // With OWN set, ours again and again, to look at with a profiler.
                if let Some(n) = std::env::var("OWN").ok().and_then(|v| v.parse::<usize>().ok()) {
                    (0..n).for_each(|_| _ = jpeg::Jpeg::new(&data, max).and_then(|j| j.each(0..j.h, &mut |_, _| ())));
                    continue;
                }
                for _ in 0..3 {
                    let t = Instant::now();
                    a = jpeg::way(&data, max).and_then(|w| jpeg::decode(&data, w));
                    best[0] = best[0].min(t.elapsed().as_secs_f64());
                    let t = Instant::now();
                    b = jpeg::Jpeg::new(&data, max).and_then(|j| {
                        let mut all = Vec::with_capacity(j.w * j.h * j.comps);
                        j.each(0..j.h, &mut |_, row| all.extend_from_slice(row))?;
                        Some((j.w, j.h, all))
                    });
                    best[1] = best[1].min(t.elapsed().as_secs_f64());
                }
                let Some(b) = b else {
                    println!("  {i}: {w} x {h}, {} bytes, left to the library", data.len());
                    continue;
                };
                own += 1;
                bytes += data.len();
                times = [times[0] + best[0], times[1] + best[1]];
                let a = a.unwrap();
                let d = a.2.iter().zip(&b.2).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                if (a.0, a.1, a.2.len()) != (b.0, b.1, b.2.len()) || d > 0 {
                    off += 1;
                    worst = worst.max(d);
                }
            }
            let rate = |t: f64| bytes as f64 / t / 1e6;
            println!("{n} JPEGs, {own} by us, {off} differ by up to {worst}; {:.1} MB: library {:.0} MB/s, ours {:.0} MB/s", bytes as f64 / 1e6, rate(times[0]), rate(times[1]));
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
            // The decoders themselves: the larger streams, with room for all.
            let large: Vec<(&Vec<u8>, usize)> = raws.iter().filter(|r| r.len() >= 64 << 10).map(|r| (r, corpeti_core::filters::inflate_all(r, 0).len() + 1024)).collect();
            let mut best = [f64::MAX; 2];
            let mut sum = 0;
            for _ in 0..5 {
                for (k, f) in [corpeti_core::filters::inflate_all, corpeti_core::inflate::inflate_small].into_iter().enumerate() {
                    let t = Instant::now();
                    sum = large.iter().map(|(r, n)| f(r, *n).len()).sum();
                    best[k] = best[k].min(t.elapsed().as_secs_f64());
                }
            }
            println!("{} from 64 KB on, {} MB: zlib-rs {:.0} MB/s, own {:.0} MB/s", large.len(), sum >> 20, sum as f64 / best[0] / 1e6, sum as f64 / best[1] / 1e6);
            let t = Instant::now();
            let mut out4 = 0;
            let mut buf = vec![0u8; 1 << 20];
            for r in raws { use std::io::Read; let mut rd = corpeti_core::inflate::ParallelInflate::new(r, 2 << 20); loop { let n = rd.read(&mut buf).unwrap(); if n == 0 { break; } out4 += n; } }
            let d = t.elapsed().as_secs_f64();
            println!("own parallel {} MB {:.1} MB/s", out4>>20, out4 as f64/d/1e6);
        }
        Some("arena") if args.len() >= 6 => arena(&args[2..]),
        Some("render") if args.len() >= 5 => {
            // render FILE PAGE(1-based) OUT.ppm [SIDE]
            let side = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(1000);
            let t = Instant::now();
            let doc = Document::open(&args[2]).expect("open");
            let page = doc.pages.page(&doc, args[3].parse::<usize>().unwrap().saturating_sub(1)).expect("page");
            let (wpt, hpt) = page.size();
            let (w, h) = fit(wpt, hpt, side);
            let r = Renderer::new(doc.clone());
            let img = r.render(&page, w, h, &Cancel::default()).expect("render");
            eprintln!("{}x{} in {:.1} ms", w, h, t.elapsed().as_secs_f64() * 1e3);
            write_ppm(&args[4], &img.pixmap).unwrap();
            // Giving back every piece of memory first takes time for nothing.
            std::process::exit(0);
        }
        Some("text") if args.len() >= 4 => {
            let doc = Document::open(&args[2]).expect("open");
            let page = doc.pages.page(&doc, args[3].parse::<usize>().unwrap().saturating_sub(1)).expect("page");
            let t = Instant::now();
            let text = Renderer::new(doc).text(&page, &Cancel::default()).expect("text");
            eprintln!("{} characters in {:.1} ms", text.chars.len(), t.elapsed().as_secs_f64() * 1e3);
            let _ = std::io::stdout().write_all(text.text.as_bytes());
        }
        _ => eprintln!("usage: corpeti info FILE... | text FILE PAGE | render FILE PAGE OUT.ppm [SIDE] | arena FILE SIDE PREFIX PAGE..."),
    }
}
