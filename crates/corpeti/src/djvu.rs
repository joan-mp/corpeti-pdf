//! corpeti djvu: make DjVu documents, combine and change them.

use corpeti_core::djvu::{self, Book, Bookmark, Leaf, NewPage, Thumbnails};
use corpeti_core::edit::parse_page_ranges;
use corpeti_core::render::Renderer;
use corpeti_core::{jpeg, Document};
use std::path::Path;
use std::sync::Arc;

pub const USAGE: &str = "corpeti djvu OUT.djvu IN[:RANGES]... [--dpi 300] [--gamma 2.2] [--rotate RANGES=DEGREES] [--annotations PAGE=FILE]\n               [--bookmarks FILE] [--thumbnails PIXELS]     (IN: DjVu, PDF, PNG, JPEG, PNM)";

type Res<T> = Result<T, String>;

enum From {
    Djvu(Arc<djvu::Document>),
    Pdf(Arc<Document>),
}

/// Width, height and colours from the top.
fn picture(path: &str, data: &[u8]) -> Res<(usize, usize, Vec<u8>)> {
    let bad = || format!("{path}: not a picture that can be read");
    if data.starts_with(b"\xFF\xD8") {
        let way = jpeg::way(data, None).filter(|w| w.comps != 4).ok_or_else(bad)?;
        let (w, h, px) = jpeg::decode(data, way).ok_or_else(bad)?;
        return Ok((w, h, if way.comps == 1 { px.into_iter().flat_map(|v| [v; 3]).collect() } else { px }));
    }
    if data.starts_with(b"\x89PNG") {
        let mut d = png::Decoder::new(std::io::Cursor::new(data));
        d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = d.read_info().map_err(|e| format!("{path}: {e}"))?;
        let mut px = vec![0; r.output_buffer_size().ok_or_else(bad)?];
        let info = r.next_frame(&mut px).map_err(|e| format!("{path}: {e}"))?;
        px.truncate(info.buffer_size());
        // What can be seen through is white behind.
        let over = |v: u8, a: u8| ((v as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
        let rgb = match info.color_type {
            png::ColorType::Rgb => px,
            png::ColorType::Rgba => px.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [r, g, b].map(|v| over(v, a))).collect(),
            png::ColorType::Grayscale => px.into_iter().flat_map(|v| [v; 3]).collect(),
            png::ColorType::GrayscaleAlpha => px.as_chunks::<2>().0.iter().flat_map(|&[v, a]| [over(v, a); 3]).collect(),
            png::ColorType::Indexed => return Err(bad()),
        };
        return Ok((info.width as usize, info.height as usize, rgb));
    }
    // PNM: P4, P5 and P6.
    let kind = *data.get(1).filter(|_| data[0] == b'P').ok_or_else(bad)?;
    let mut at = 2;
    let mut number = || {
        loop {
            match data.get(at)? {
                b'#' => at += data[at..].iter().position(|&b| b == b'\n')?,
                b if b.is_ascii_whitespace() => at += 1,
                _ => break,
            }
        }
        let n = data[at..].iter().take_while(|b| b.is_ascii_digit()).count();
        at += n;
        std::str::from_utf8(&data[at - n..at]).ok()?.parse::<usize>().ok().filter(|&n| n > 0 && n < 1 << 16)
    };
    let (w, h) = (number().ok_or_else(bad)?, number().ok_or_else(bad)?);
    if kind != b'4' && number() != Some(255) {
        return Err(bad());
    }
    let px = data.get(at + 1..).ok_or_else(bad)?;
    let rgb: Vec<u8> = match kind {
        b'4' => {
            let row = w.div_ceil(8);
            let px = px.get(..row * h).ok_or_else(bad)?;
            (0..w * h).flat_map(|i| [if px[i / w * row + i % w / 8] << (i % w % 8) & 128 != 0 { 0 } else { 255 }; 3]).collect()
        }
        b'5' => px.iter().take(w * h).flat_map(|&v| [v; 3]).collect(),
        b'6' => px.iter().take(3 * w * h).copied().collect(),
        _ => return Err(bad()),
    };
    if rgb.len() == 3 * w * h { Ok((w, h, rgb)) } else { Err(bad()) }
}

/// Lines with a title, `|` and a page, two spaces before it for each level.
fn bookmarks(text: &str) -> Vec<Bookmark> {
    let mut out: Vec<Bookmark> = Vec::new();
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        let (title, to) = l.rsplit_once('|').unwrap_or((l, ""));
        let level = (l.len() - l.trim_start().len()) / 2;
        let page = to.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1));
        let url = if page.is_none() { to.trim().to_string() } else { String::new() };
        out.push(Bookmark { title: title.trim().to_string(), level: level.min(out.last().map_or(0, |b| b.level + 1)), page, url });
    }
    out
}

pub fn run(args: &[String]) -> Res<String> {
    let out = Path::new(&args[0]);
    let mut inputs = Vec::new();
    let mut options = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.strip_prefix("--") {
            Some(name) => options.push((name, it.next().ok_or(format!("{a} needs a value"))?.as_str())),
            None => inputs.push(a.as_str()),
        }
    }
    let last = |name: &str| options.iter().rev().find(|o| o.0 == name).map(|o| o.1);
    let known = ["dpi", "gamma", "rotate", "annotations", "bookmarks", "thumbnails"];
    if let Some(o) = options.iter().find(|o| !known.contains(&o.0)) {
        return Err(format!("unknown option --{}", o.0));
    }
    let number = |name: &str, or: f64, from: f64, to: f64| match last(name) {
        None => Ok(or),
        Some(v) => v.parse::<f64>().ok().filter(|v| (from..=to).contains(v)).ok_or(format!("--{name}: a number from {from} to {to}")),
    };
    let dpi = number("dpi", 300.0, 25.0, 1200.0)? as u16;
    let gamma = (number("gamma", 2.2, 0.3, 5.0)? * 10.0).round() as u8;
    let thumbnails = number("thumbnails", 128.0, 0.0, 512.0)? as u32;

    // Where each page comes from: a document and its page, or a picture.
    let mut from: Vec<From> = Vec::new();
    let mut plan: Vec<(usize, usize)> = Vec::new();
    let mut pictures = Vec::new();
    for raw in inputs {
        let (file, range) = match raw.rsplit_once(':') {
            Some((f, r)) if !Path::new(raw).exists() => (f, Some(r)),
            _ => (raw, None),
        };
        let head = std::fs::File::open(file).and_then(|mut f| {
            let mut b = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(&mut f, 1024), &mut b).map(|_| b)
        });
        let head = head.map_err(|e| format!("{file}: {e}"))?;
        let count = if head.starts_with(b"AT&T") || head.starts_with(b"FORM") {
            let d = Arc::new(djvu::Document::open(file).map_err(|e| format!("{file}: {e}"))?);
            let n = d.page_count();
            from.push(From::Djvu(d));
            n
        } else if head.windows(5).any(|w| w == b"%PDF-") {
            let d = Document::open(file).map_err(|e| format!("{file}: {e}"))?;
            let n = d.pages.count();
            from.push(From::Pdf(d));
            n
        } else {
            let data = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            pictures.push(picture(file, &data)?);
            plan.push((usize::MAX, pictures.len() - 1));
            continue;
        };
        let pages = match range {
            Some(r) => parse_page_ranges(r, count).map_err(|e| format!("{file}:{r}: {e}"))?,
            None => (0..count).collect(),
        };
        plan.extend(pages.into_iter().map(|p| (from.len() - 1, p)));
    }
    if plan.is_empty() {
        return Err("no pages".into());
    }

    let mut turns = vec![0u32; plan.len()];
    let mut notes = vec![String::new(); plan.len()];
    for (name, value) in &options {
        let pair = || value.split_once('=').ok_or(format!("--{name}: PAGES=VALUE"));
        match *name {
            "rotate" => {
                let (pages, by) = pair()?;
                let by = by.parse::<i32>().ok().filter(|d| d % 90 == 0).ok_or("--rotate: 90, 180 or 270 degrees")?;
                for p in parse_page_ranges(pages, plan.len()).map_err(|e| format!("--rotate: {e}"))? {
                    // Degrees go to the right.
                    turns[p] += (-by / 90).rem_euclid(4) as u32;
                }
            }
            "annotations" => {
                let (page, file) = pair()?;
                let p = page.parse::<usize>().ok().filter(|p| (1..=plan.len()).contains(p)).ok_or("--annotations: no such page")?;
                notes[p - 1] += &std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            }
            _ => {}
        }
    }

    let renderers: Vec<Option<Renderer>> = from.iter().map(|f| if let From::Pdf(d) = f { Some(Renderer::new(d.clone())) } else { None }).collect();
    let mut book = Book { thumbnails: if thumbnails > 0 && plan.len() > 1 { Thumbnails::Drawn(thumbnails) } else { Thumbnails::None }, ..Default::default() };
    for (i, &(f, p)) in plan.iter().enumerate() {
        let new = |mut n: NewPage| {
            n.gamma = gamma;
            n.turns = (n.turns + turns[i]) % 4;
            n.notes += &notes[i];
            Leaf::New(Box::new(n))
        };
        let failed = |e| format!("page {}: {e}", i + 1);
        book.leaves.push(match from.get(f) {
            None => {
                let (w, h, px) = &pictures[p];
                new(NewPage::from_picture(*w, *h, dpi, px).map_err(failed)?)
            }
            Some(From::Djvu(d)) => Leaf::Copy { doc: d.clone(), page: p, turns: turns[i], notes: notes[i].clone() },
            Some(From::Pdf(d)) => {
                let mut page = d.pages.page(d, p).map_err(|e| format!("page {}: {e}", i + 1))?;
                // Drawn as it will be: then text and links are right.
                page.rotate = (page.rotate - 90 * turns[i] as i32).rem_euclid(360);
                let r = renderers[f].as_ref().ok_or("no renderer")?;
                let to = |q: usize| plan.iter().position(|&o| o == (f, q));
                let mut n = djvu::from_pdf(r, &page, dpi, &to).map_err(failed)?;
                (n.gamma, n.notes) = (gamma, n.notes + &notes[i]);
                Leaf::New(Box::new(n))
            }
        });
    }
    match last("bookmarks") {
        Some(f) => book.outline = bookmarks(&std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?),
        None => {
            for (i, f) in from.iter().enumerate() {
                match f {
                    From::Djvu(d) => book.keep_outline(d),
                    From::Pdf(d) => book.keep_pdf_outline(d, &|q| plan.iter().position(|&o| o == (i, q))),
                }
            }
        }
    }
    let data = book.write().map_err(|e| e.to_string())?;
    // The old file may be one that is read: put the new one in its place.
    let tmp = out.with_extension("corpeti.tmp");
    let done = std::fs::write(&tmp, &data).and_then(|_| std::fs::rename(&tmp, out));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", out.display()));
    }
    Ok(format!("{} pages -> {} ({:.1} KB)", plan.len(), out.display(), data.len() as f64 / 1024.0))
}
