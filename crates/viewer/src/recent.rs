//! Files read lately and how far, kept between runs.

use crate::view::Fit;
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Debug)]
pub struct Seen {
    pub path: PathBuf,
    pub page: usize,
    pub y: f64,
    pub fit: Fit,
    /// Logical pixels per point.
    pub scale: f64,
}

#[derive(Default)]
pub struct Recent {
    /// Where it is kept; nowhere if None.
    file: Option<PathBuf>,
    /// The last one first.
    pub list: Vec<Seen>,
    /// Window size in logical pixels.
    pub window: Option<(f64, f64, bool)>,
}

const MOST: usize = 100;

impl Recent {
    /// Read the list kept by this user.
    pub fn load() -> Recent {
        let dir = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")));
        let file = dir.map(|d| d.join("corpeti-pdf/recent"));
        let text = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        Recent { file, ..parse(&text) }
    }

    pub fn get(&self, p: &Path) -> Option<&Seen> {
        self.list.iter().find(|s| s.path == p)
    }

    pub fn put(&mut self, s: Seen) {
        self.list.retain(|o| o.path != s.path);
        self.list.insert(0, s);
        self.list.truncate(MOST);
    }

    pub fn forget(&mut self, p: &Path) {
        self.list.retain(|o| o.path != p);
    }

    pub fn save(&self) {
        let Some(f) = &self.file else { return };
        let Some(dir) = f.parent() else { return };
        let tmp = f.with_extension("new");
        let _ = std::fs::create_dir_all(dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        if std::fs::write(&tmp, self.text()).is_ok() {
            let _ = std::fs::rename(&tmp, f);
        }
    }

    fn text(&self) -> String {
        let mut out = String::new();
        if let Some((w, h, max)) = self.window {
            out += &format!("window\t{w}\t{h}\t{}\n", max as u8);
        }
        for s in &self.list {
            let Some(p) = s.path.to_str().filter(|p| !p.contains(['\n', '\t'])) else { continue };
            let fit = match s.fit {
                Fit::Auto => "auto",
                Fit::Width => "width",
                Fit::Page => "page",
                Fit::Free => "free",
            };
            out += &format!("file\t{}\t{:.4}\t{fit}\t{:.5}\t{p}\n", s.page, s.y, s.scale);
        }
        out
    }
}

fn parse(text: &str) -> Recent {
    let mut r = Recent::default();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let num = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
        match f[..] {
            ["window", _, _, max] => {
                if let (Some(w), Some(h)) = (num(1), num(2)) {
                    r.window = Some((w.clamp(300.0, 1e4), h.clamp(200.0, 1e4), max == "1"));
                }
            }
            ["file", _, _, fit, _, path] => {
                let fit = match fit {
                    "width" => Fit::Width,
                    "page" => Fit::Page,
                    "free" => Fit::Free,
                    _ => Fit::Auto,
                };
                if let (Some(page), Some(y), Some(scale)) = (num(1), num(2), num(4)) {
                    r.list.push(Seen { path: path.into(), page: page.max(0.0) as usize, y: y.clamp(-1.0, 2.0), fit, scale: scale.clamp(1e-6, 1e4) });
                }
            }
            _ => {}
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_comes_back_as_it_was() {
        let mut r = Recent { window: Some((900.0, 700.0, true)), ..Default::default() };
        let one = Seen { path: "/a/One file.pdf".into(), page: 3, y: 0.25, fit: Fit::Free, scale: 1.5 };
        r.put(one.clone());
        r.put(Seen { path: "/b.pdf".into(), ..one.clone() });
        r.put(Seen { page: 4, ..one.clone() });
        let back = parse(&(r.text() + "file\tx\nrubbish\n"));
        assert_eq!((back.list.len(), back.window), (2, r.window));
        assert_eq!(back.list, r.list);
        assert_eq!(back.get(Path::new("/a/One file.pdf")).unwrap().page, 4);
    }
}
