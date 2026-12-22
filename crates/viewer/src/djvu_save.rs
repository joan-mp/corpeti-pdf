//! The document as it is now, with all that was changed, as DjVu.

use crate::djvu_ui;
use crate::pool::{PageEntry, PageSource};
use corpeti_core::annot::{Annotation, FormUpdate};
use corpeti_core::djvu::{from_pdf_as, zones, Book, Document, Leaf, NewPage, Notes, Thumbnails};
use corpeti_core::edit::{build_pdf, PageSpec};
use corpeti_core::geom::Rect;
use corpeti_core::render::Renderer;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub struct Job {
    pub pages: Vec<PageEntry>,
    pub annotations: HashMap<usize, Vec<Annotation>>,
    pub forms: HashMap<usize, Vec<FormUpdate>>,
}

/// For pages of PDF documents.
const DPI: u16 = 300;

/// Quarters to the left for degrees to the right.
fn quarters(rotate_delta: i32) -> u32 {
    (-rotate_delta).div_euclid(90).rem_euclid(4) as u32
}

impl Job {
    /// Where a page of a document is now.
    fn place(&self, doc_id: usize, page: usize) -> Option<usize> {
        let at = self.pages.iter().position(|e| e.doc_id == doc_id && e.page == page);
        // A page that was redacted is a document of its own.
        at.or_else(|| Some(page).filter(|&p| doc_id == 0 && self.pages.get(p).is_some_and(|e| e.doc_id != 0 && matches!(&e.source, PageSource::Pdf(d) if d.pages.count() == 1))))
    }

    pub fn write(&self) -> Result<Vec<u8>, String> {
        let mut book = Book::default();
        let mut renderers: HashMap<usize, Renderer> = HashMap::new();
        for (i, e) in self.pages.iter().enumerate() {
            let failed = |e: corpeti_core::Error| format!("Page {}: {e}", i + 1);
            let none = Vec::new();
            let marks = self.annotations.get(&i).unwrap_or(&none);
            book.leaves.push(match &e.source {
                PageSource::Djvu(d) => {
                    let doc = d.doc();
                    let turns = quarters(e.rotate_delta);
                    match djvu_ui::from_annotations(marks, Rect::new(0.0, 0.0, d.page_size_pt(e.page).0, d.page_size_pt(e.page).1), e.rotate_delta, d.dpi(e.page)) {
                        Some(notes) => Leaf::Copy { doc, page: e.page, turns, notes },
                        None => {
                            // Something DjVu has nothing for: it becomes part of the picture.
                            let dpi = d.dpi(e.page).clamp(100.0, 300.0);
                            let pdf = d.page_as_pdf_doc(e.page, dpi, &[]).ok_or(format!("Page {} can’t be drawn", i + 1))?;
                            let mut new = drawn(PageSpec { annotations: marks.clone(), ..PageSpec::new(pdf, 0) }, dpi as u16).map_err(failed)?;
                            new.text = zones(&d.page_text(e.page), new.w as i32, new.h as i32, new.dpi as f64 / 72.0);
                            let k = new.dpi as f64 / d.dpi(e.page);
                            new.notes = d.notes(e.page).areas.iter().map(|a| a.scaled(k).text()).collect();
                            let one = Book { leaves: vec![Leaf::New(Box::new(new))], ..Default::default() }.write().map_err(failed)?;
                            Leaf::Copy { doc: Arc::new(Document::from_bytes(one).map_err(failed)?), page: 0, turns, notes: String::new() }
                        }
                    }
                }
                PageSource::Pdf(d) => {
                    let to = |p: usize| self.place(e.doc_id, p);
                    let turned = |d: &corpeti_core::Document, p: usize, by: i32| {
                        d.pages.page(d, p).map(|mut p| {
                            p.rotate = (p.rotate + by).rem_euclid(360);
                            p
                        })
                    };
                    let page = turned(d, e.page, e.rotate_delta).map_err(failed)?;
                    let forms = self.forms.get(&i);
                    let notes = djvu_ui::from_annotations(marks, page.crop_box, page.rotate, DPI as f64);
                    let marks = if notes.is_some() { &none } else { marks };
                    let new = if marks.is_empty() && forms.is_none() {
                        let r = renderers.entry(e.doc_id).or_insert_with(|| Renderer::new(d.clone()));
                        from_pdf_as(r, &page, DPI, &to, d, &page)
                    } else {
                        let spec = PageSpec { annotations: marks.clone(), form_updates: forms.cloned().unwrap_or_default(), ..PageSpec::rotated(d.clone(), e.page, e.rotate_delta) };
                        build_pdf(&[spec]).and_then(corpeti_core::Document::from_bytes).and_then(|one| {
                            let own = turned(&one, 0, 0)?;
                            from_pdf_as(&Renderer::new(one), &own, DPI, &to, d, &page)
                        })
                    };
                    {
                        let mut new = new.map_err(failed)?;
                        // It may have fewer pixels than was asked for.
                        let k = new.dpi as f64 / DPI as f64;
                        let areas = Notes::read(&notes.unwrap_or_default()).areas;
                        new.notes.extend(areas.iter().map(|a| a.scaled(k).text()));
                        Leaf::New(Box::new(new))
                    }
                }
            });
        }
        // The bookmarks and small pictures of every document that is in it.
        let mut seen = Vec::new();
        for e in self.pages.iter() {
            if seen.contains(&e.doc_id) {
                continue;
            }
            seen.push(e.doc_id);
            let to = |p: usize| self.place(e.doc_id, p);
            match &e.source {
                PageSource::Djvu(d) => {
                    let doc = d.doc();
                    book.keep_outline_as(&doc, &to);
                    for p in 0..doc.page_count() {
                        let copied = |i: usize| matches!(&book.leaves[i], Leaf::Copy { doc: d, .. } if Arc::ptr_eq(d, &doc));
                        if let Some(i) = to(p).filter(|&i| !copied(i)) {
                            book.instead.push((i, doc.clone(), p));
                        }
                    }
                    if d.doc().thumbnail(e.page).is_some() {
                        book.thumbnails = Thumbnails::Drawn(128);
                    }
                }
                PageSource::Pdf(d) => book.keep_pdf_outline(d, &to),
            }
        }
        book.write().map_err(|e| e.to_string())
    }
}

fn drawn(spec: PageSpec, dpi: u16) -> corpeti_core::error::Result<NewPage> {
    let one = corpeti_core::Document::from_bytes(build_pdf(&[spec])?)?;
    let page = one.pages.page(&one, 0)?;
    from_pdf_as(&Renderer::new(one.clone()), &page, dpi, &|_| None, &one, &page)
}

/// Put it in place of what is there in one step: the old file may still be
/// in use, and must never be written into.
pub fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    // Of a link, it is the file that it leads to.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let write = || {
        std::fs::write(&tmp, data)?;
        if let Ok(m) = std::fs::metadata(&path) {
            std::fs::set_permissions(&tmp, m.permissions())?;
        }
        crate::platform::put_in_place(&tmp, &path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::djvu::DjvuDoc;
    use corpeti_core::djvu::{Shape, Show};

    fn sample() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/data/sample.djvu")
    }

    fn picture(d: &DjvuDoc, page: usize) -> Vec<u32> {
        d.render_page(page, 0.5, [0, 0, 200, 200], 0).expect("a picture").0
    }

    /// The mean difference of their colours.
    fn apart(a: &[u32], b: &[u32]) -> f64 {
        let of = |v: u32| [v >> 16 & 255, v >> 8 & 255, v & 255].map(f64::from);
        let all: f64 = a.iter().zip(b).map(|(a, b)| of(*a).iter().zip(of(*b)).map(|(a, b)| (a - b).abs()).sum::<f64>()).sum();
        all / a.len() as f64 / 3.0
    }

    #[test]
    fn edits_are_saved() {
        let dir = std::env::temp_dir().join(format!("corpeti-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let d = DjvuDoc::open(&sample()).expect("opened");
        // The third page first, the second one turned, the fourth gone, the
        // first one stamped, and one of a PDF document at the end.
        let pdf = d.page_as_pdf_doc(3, 100.0, &[]).expect("a PDF");
        let page = |p, turn| PageEntry::djvu(d.clone(), 0, p, turn);
        let pages = vec![page(2, 0), page(1, 90), page(4, 0), page(0, 0), PageEntry::pdf(pdf, 1, 0, 0)];
        let (w, h) = d.page_size_pt(1);
        let mark = Annotation::RectShape { rect: Rect::new(10.0, 20.0, 40.0, 30.0), color: [1.0, 0.0, 0.0], width: 1.0, fill: Some([0.0, 0.0, 1.0]) };
        let image = Annotation::Signature { rect: Rect::new(50.0, 50.0, 150.0, 100.0), strokes: vec![], image_rgba: Some((1, 1, vec![0, 200, 0, 255])), color: [0.0; 3], stroke_width: 1.0, flatten: true };
        let note = Annotation::StickyNote { x: 30.0, y: 60.0, color: [1.0, 1.0, 0.0], text: "on a PDF page".into() };
        let annotations = HashMap::from([(1, vec![mark]), (3, vec![image]), (4, vec![note])]);
        d.set_show(Show { ink: false, ..Show::ALL });
        let data = Job { pages, annotations, forms: HashMap::new() }.write().expect("written");
        d.set_show(Show::ALL);
        let path = dir.join("saved.djvu");
        std::fs::write(&path, "there before").expect("written");
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o640)).expect("set");
        replace(&path, &data).expect("replaced");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).expect("there").permissions()) & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(&dir).expect("a folder").count(), 1);

        let new = DjvuDoc::open(&path).expect("opened again");
        assert_eq!(new.page_count(), 5);
        assert!(picture(&new, 0) == picture(&d, 2) && picture(&new, 2) == picture(&d, 4));
        let (a, b) = (new.page_size_pt(1), (h, w));
        assert!((a.0 - b.0).abs() < 1.0 && (a.1 - b.1).abs() < 1.0);
        assert!(new.render_page(1, 0.5, [0, 0, 200, 200], 0).map(|p| p.0) == d.render_page(1, 0.5, [0, 0, 200, 200], 90).map(|p| p.0));
        // Turned to the right, x goes down and y goes to the right.
        let k = d.dpi(1) / 72.0;
        let blue = new.notes(1).areas.iter().find(|a| a.marked.is_some_and(|m| m.0 == [0, 0, 255])).map(|a| a.shape.bounds()).expect("the mark");
        for (is, was) in blue.iter().zip([20.0, w - 40.0, 30.0, w - 10.0]) {
            assert!((*is as f64 - was * k).abs() <= 1.0, "{blue:?}");
        }
        // Links go where the pages went.
        let doc = new.doc();
        assert_eq!(new.notes(1).areas.iter().filter_map(|a| doc.target(&a.url, Some(1))).collect::<Vec<_>>(), [0, 0, 3]);
        assert_eq!(new.outline().iter().find(|o| o.title == "Bit by bit").and_then(|o| o.page), Some(2));
        // The picture became part of the page, next to all that was there.
        let (was, is) = (d.render_page(0, 1.0, [0, 0, 400, 560], 0).expect("one").0, new.render_page(3, 1.0, [0, 0, 400, 560], 0).expect("one").0);
        let at = (h - 75.0) as usize * 400 + 100;
        assert!(is[at] >> 8 & 255 > 150 && is[at] >> 16 & 255 < 60, "{:06x}", is[at]);
        assert!(apart(&was[..400 * 300], &is[..400 * 300]) < 6.0, "{}", apart(&was, &is));
        assert!(new.page_text(3).chars.len() > 200);
        // The page that was a PDF one.
        assert!(apart(&picture(&new, 4), &picture(&d, 3)) < 6.0);
        assert!(new.notes(4).areas.iter().any(|a| a.pin && a.comment == "on a PDF page" && matches!(a.shape, Shape::Text(_))));
        let _ = std::fs::remove_dir_all(&dir); // Windows keeps what is open
    }

    #[test]
    fn a_file_that_grows() {
        let dir = std::env::temp_dir().join(format!("corpeti-grow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let (path, all) = (dir.join("a.djvu"), std::fs::read(sample()).expect("the sample"));
        std::fs::write(&path, &all[..all.len() * 9 / 10]).expect("written");
        let d = DjvuDoc::open(&path).expect("opened");
        assert!(d.is_partial() && !d.is_coming(0) && d.is_coming(4));
        assert!(d.look_again().is_empty(), "nothing has changed");
        let before = picture(&d, 4);
        std::fs::write(&path, &all).expect("written");
        assert_eq!(d.look_again(), [4]);
        let whole = DjvuDoc::open(&sample()).expect("opened");
        assert!(!d.is_partial() && picture(&d, 4) == picture(&whole, 4) && before != picture(&d, 4));

        // The same in files of their own, which arrive one after the other.
        let long = |at: usize| u32::from_be_bytes(all[at..at + 4].try_into().expect("four")) as usize;
        let (count, end) = (all[25] as usize * 256 + all[26] as usize, 24 + long(20));
        let names = [&[all[24] & 0x7f, all[25], all[26]], &all[27 + 4 * count..end]].concat();
        let index = [b"AT&TFORM", &(names.len() as u32 + 12).to_be_bytes()[..], b"DJVMDIRM", &(names.len() as u32).to_be_bytes(), &names].concat();
        std::fs::write(dir.join("index.djvu"), index).expect("written");
        let d = DjvuDoc::open(&dir.join("index.djvu")).expect("opened");
        let names = d.others();
        assert!(d.is_partial() && names.len() == count && d.render_page(4, 0.5, [0, 0, 9, 9], 0).is_none());
        for (i, name) in names.iter().enumerate() {
            let at = long(27 + 4 * i);
            let part = [b"AT&T", &all[at..at + 8 + long(at + 4)]].concat();
            let page = (0..5).find(|&p| name.contains(&format!("p000{}", p + 1)));
            // One half first, which is looked at.
            std::fs::write(dir.join(name), &part[..part.len() / 2]).expect("written");
            let _ = d.look_again();
            let half = page.and_then(|p| d.render_page(p, 0.5, [0, 0, 200, 200], 0));
            std::fs::write(dir.join(name), &part).expect("written");
            assert_eq!(d.look_again(), page.into_iter().collect::<Vec<_>>(), "{name}");
            if let Some(p) = page {
                assert!(picture(&d, p) == picture(&whole, p) && (p != 4 || half.is_none_or(|h| h.0 != picture(&d, p))));
            }
        }
        assert!(!d.is_partial());
        let _ = std::fs::remove_dir_all(&dir); // Windows keeps what is open
    }
}
