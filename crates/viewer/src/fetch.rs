//! Documents from the web. `curl` brings them, as nothing in here speaks to
//! a network, and what is there can be read while the rest is on its way.

use crate::app::{Event, Tell};
use crate::djvu::DjvuDoc;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub fn is_url(s: &str) -> bool {
    let kind = s.split_once("://").map(|k| k.0.to_ascii_lowercase());
    kind.is_some_and(|k| k == "http" || k == "https") && !s.contains(|c: char| c.is_control() || c.is_whitespace())
}

/// A download, which ends when this is dropped. Its files go as well.
pub struct Download {
    pub dir: PathBuf,
    /// While this is open, the folder is in use.
    lock: Option<std::fs::File>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    child: Mutex<Option<Child>>,
    stop: AtomicBool,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(c) = &mut *self.shared.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.lock = None;
        if std::fs::remove_dir_all(&self.dir).is_err() && self.dir.exists() {
            // Windows keeps files that are still shown. They soon are not; if
            // the program ends before that, the next download sees to it.
            let dir = std::mem::take(&mut self.dir);
            std::thread::spawn(move || {
                for _ in 0..40 {
                    std::thread::sleep(Duration::from_millis(250));
                    if std::fs::remove_dir_all(&dir).is_ok() {
                        return;
                    }
                }
            });
        }
    }
}

/// The file that says that a folder is in use.
const LOCK: &str = ".in-use";

/// Delete folders that were left behind. Only on Windows does that happen, and
/// only there can the lock not be deleted while its owner is running.
#[cfg(windows)]
fn sweep() {
    for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let ours = e.file_name().to_str().and_then(|n| n.strip_prefix("corpeti-")?.split_once('-')).is_some_and(|(a, b)| [a, b].iter().all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())));
        // Without a lock it is half deleted, unless it was made just now.
        let old = || e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|t| t > Duration::from_secs(60)));
        let free = || match std::fs::remove_file(e.path().join(LOCK)) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound && old(),
        };
        if ours && free() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn lock(dir: &Path) -> Option<std::fs::File> {
    let mut o = std::fs::File::options();
    o.write(true).create_new(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 0);
    o.open(dir.join(LOCK)).ok()
}

/// The last part of the address as a name for a file.
fn file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let last = path.split_once("://").map_or(path, |p| p.1).rsplit_once('/').map_or("", |p| p.1);
    let mut raw = Vec::new();
    let mut it = last.as_bytes().iter();
    while let Some(&b) = it.next() {
        let code = |s: &[u8]| std::str::from_utf8(s).ok().and_then(|s| u8::from_str_radix(s, 16).ok());
        match (b, it.as_slice()) {
            (b'%', [x, y, ..]) if code(&[*x, *y]).is_some() => {
                raw.push(code(&[*x, *y]).unwrap_or(b'_'));
                it.nth(1);
            }
            _ => raw.push(b),
        }
    }
    let name: String = String::from_utf8_lossy(&raw).chars().map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '_' } else { c }).take(120).collect();
    let name = name.trim_matches(['.', ' ']);
    if name.is_empty() { "document".into() } else { name.into() }
}

/// The address of a file next to another.
fn beside(url: &str, name: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let base = path.rfind('/').map_or(path, |i| &path[..=i]);
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    name.bytes().fold(base.to_string(), |s, b| if plain(b) { s + &char::from(b).to_string() } else { s + &format!("%{b:02X}") })
}

fn new_dir() -> std::io::Result<PathBuf> {
    static N: AtomicUsize = AtomicUsize::new(0);
    loop {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("corpeti-{}-{n}", std::process::id()));
        #[cfg(unix)]
        let made = std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir);
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&dir);
        match made {
            // Left behind by another one, or put there: never use it.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => {}
            r => return r.map(|_| dir),
        }
    }
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Bring files and call `look` now and then.
    fn run(&self, files: &[(String, PathBuf)], mut look: impl FnMut()) -> Result<(), String> {
        let r = self.curl(files, files.len() > 1, &mut look);
        match r {
            // Before 7.66, as on older Windows, it does not know how to bring
            // several at once.
            Err((Some(2), _)) if files.len() > 1 => self.curl(files, false, &mut look),
            r => r,
        }
        .map_err(|e| e.1)
    }

    /// The error comes with the number that curl ended with.
    fn curl(&self, files: &[(String, PathBuf)], at_once: bool, look: &mut impl FnMut()) -> Result<(), (Option<i32>, String)> {
        let mut c = crate::platform::helper("curl");
        c.args(["--globoff", "--silent", "--show-error", "--fail", "--location", "--max-redirs", "10", "--connect-timeout", "20"]);
        c.args(["--proto", "=http,https", "--proto-redir", "=http,https"]);
        if at_once {
            c.args(["--parallel", "--parallel-max", "4"]);
        }
        for (url, to) in files {
            c.arg("--output").arg(to).args(["--url", url]);
        }
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        {
            let mut slot = self.child.lock();
            if self.stopped() {
                return Err((None, String::new()));
            }
            *slot = Some(c.spawn().map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => (None, "Opening addresses needs the program curl, which isn’t installed.".to_string()),
                _ => (None, format!("curl: {e}")),
            })?);
        }
        loop {
            std::thread::sleep(Duration::from_millis(150));
            if self.stopped() {
                return Err((None, String::new()));
            }
            let done = self.child.lock().as_mut().and_then(|c| c.try_wait().ok().flatten());
            look();
            if let Some(status) = done {
                let mut said = String::new();
                if let Some(e) = self.child.lock().take().and_then(|c| c.stderr) {
                    let _ = std::io::Read::read_to_string(&mut std::io::Read::take(e, 2000), &mut said);
                }
                let said = said.lines().next().unwrap_or("The download failed.").trim_start_matches("curl: ").to_string();
                return if status.success() { Ok(()) } else { Err((status.code(), said)) };
            }
        }
    }
}

/// Begin to download. DjVu documents open as soon as there is a part of them,
/// others once they are complete.
pub fn start(url: &str, seq: u64, tell: Tell) -> Result<(Download, PathBuf), String> {
    #[cfg(windows)]
    sweep();
    let dir = new_dir().map_err(|e| format!("Can’t make a folder for it: {e}"))?;
    let path = dir.join(file_name(url));
    let shared = Arc::new(Shared::default());
    let d = Download { dir: dir.clone(), lock: lock(&dir), shared: shared.clone() };
    let (url, to) = (url.to_string(), path.clone());
    let run = move || {
        let mut open: Option<Arc<DjvuDoc>> = None;
        let try_open = |open: &mut Option<Arc<DjvuDoc>>| {
            if open.is_none() && has_magic(&to) {
                if let Ok(d) = DjvuDoc::open(&to) {
                    *d.loading.lock() = Some(true);
                    *open = Some(d.clone());
                    let outline = d.outline();
                    tell(Event::OpenedDjvu { seq, path: to.clone(), result: Ok((d, outline)) });
                }
            }
        };
        let done = shared.run(&[(url.clone(), to.clone())], || try_open(&mut open));
        if shared.stopped() {
            return;
        }
        let finished = |d: &DjvuDoc| {
            *d.loading.lock() = Some(false);
            tell(Event::Wake);
        };
        match (done, open) {
            (Err(e), None) => return tell(Event::Fetched { seq, path: to.clone(), result: Err(e) }),
            (Err(e), Some(d)) => {
                finished(&d);
                tell(Event::Toast(format!("The download stopped: {e}")));
            }
            (Ok(()), None) => return tell(Event::Fetched { seq, path: to.clone(), result: Ok(()) }),
            (Ok(()), Some(d)) => {
                // Its pages may be files of their own.
                let pages = d.look_again();
                if !pages.is_empty() {
                    tell(Event::Grown { doc: d.clone(), pages });
                }
                let others = d.others();
                let dir = to.parent().unwrap_or(Path::new("")).to_path_buf();
                let mut failed = None;
                for some in others.chunks(32) {
                    let files: Vec<_> = some.iter().filter(|n| Some(n.as_str()) != to.file_name().and_then(|n| n.to_str())).map(|n| (beside(&url, n), dir.join(n))).collect();
                    if let Err(e) = shared.run(&files, || {}) {
                        if shared.stopped() {
                            return;
                        }
                        // The others may still be there.
                        failed = Some(e);
                    }
                }
                finished(&d);
                if let Some(e) = failed {
                    tell(Event::Toast(format!("Part of it can’t be downloaded: {e}")));
                }
            }
        }
    };
    std::thread::Builder::new().name("fetch".into()).spawn(run).map_err(|e| e.to_string())?;
    Ok((d, path))
}

fn has_magic(p: &Path) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).is_ok() && &head == b"AT&TFORM"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_names() {
        assert!(is_url("https://a.org/x.djvu") && is_url("HTTP://a/b"));
        assert!(!is_url("file:///x") && !is_url("/home/x") && !is_url("https://a b") && !is_url("--output"));
        assert_eq!(file_name("https://a.org/d/My%20book.djvu?x=/1#2"), "My book.djvu");
        assert_eq!(file_name("https://a.org/..%2F..%2Fetc"), "_.._etc");
        assert_eq!(file_name("https://a.org"), "document");
        assert_eq!(file_name("https://a.org/%"), "%");
        assert_eq!(beside("https://a.org/d/index.djvu?q=/x", "p 1&.djvu"), "https://a.org/d/p%201%26.djvu");
    }
}
