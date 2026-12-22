//! What differs between systems outside the window itself: folders, file
//! dialogs, opening links, and putting a file in the place of another.

use std::io;
use std::path::{Path, PathBuf};

pub use sys::*;

/// What a file dialog is to choose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    Open,
    /// One or more files.
    Several,
    Folder,
    Save,
}

/// The one file or folder chosen, if any. Waits for the reader: not for the
/// thread of the window. Filters are written "Name | *.a *.b"; the dialog
/// begins in `dir`, with `name` filled in.
pub fn choose_one(pick: Pick, title: &str, filters: &[&str], dir: Option<&Path>, name: Option<&str>) -> Option<PathBuf> {
    choose(pick, title, filters, dir, name).into_iter().next()
}

/// A dialog to save under a name like `suggested`.
pub fn choose_save(title: &str, filters: &[&str], suggested: &Path) -> Option<PathBuf> {
    let dir = suggested.parent().filter(|d| !d.as_os_str().is_empty());
    let name = suggested.file_name().map(|n| n.to_string_lossy());
    choose_one(Pick::Save, title, filters, dir, name.as_deref())
}

/// Write a copy of (part of) a document where the reader said, which may be
/// over a document that is open.
pub fn export(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if cfg!(windows) { write_file(path, bytes) } else { std::fs::write(path, bytes) }
}

/// Put a file in the place of another, which may be open.
pub fn put_in_place(new: &Path, old: &Path) -> io::Result<()> {
    replace(new, old)
}

/// Write all of a file or, if that fails, leave the old one.
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("corpeti.tmp");
    std::fs::write(&tmp, bytes).and_then(|_| replace(&tmp, path)).or_else(|_| {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, bytes)
    })
}

#[cfg(not(windows))]
mod sys {
    use super::*;
    use std::process::{Command, Stdio};

    pub fn state_dir() -> Option<PathBuf> {
        std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))
    }

    pub fn cache_dir() -> Option<PathBuf> {
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    }

    pub fn data_dir() -> Option<PathBuf> {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    }

    pub fn home() -> Option<String> {
        std::env::var("HOME").ok()
    }

    /// The path in a file:// address; anything else as it is.
    pub fn local_path(s: &str) -> &str {
        s.strip_prefix("file://").unwrap_or(s)
    }

    /// A program that works for us out of sight.
    pub fn helper(name: &str) -> Command {
        Command::new(name)
    }

    pub fn open_uri(uri: &str) {
        if let Ok(mut c) = Command::new("xdg-open").arg(uri).spawn() {
            std::thread::spawn(move || c.wait());
        }
    }

    pub(super) fn replace(new: &Path, old: &Path) -> io::Result<()> {
        std::fs::rename(new, old)
    }

    pub(super) fn zenity_args(pick: Pick, title: &str, filters: &[&str], dir: Option<&Path>, name: Option<&str>) -> Vec<String> {
        let mut a = vec!["--file-selection".to_string()];
        match pick {
            Pick::Open => {}
            Pick::Several => a.extend(["--multiple".into(), "--separator=\n".into()]),
            Pick::Folder => a.push("--directory".into()),
            Pick::Save => a.extend(["--save".into(), "--confirm-overwrite".into()]),
        }
        a.push(format!("--title={title}"));
        a.extend(filters.iter().map(|f| format!("--file-filter={f}")));
        match (dir, name) {
            (Some(d), n) => a.push(format!("--filename={}/{}", d.display(), n.unwrap_or(""))),
            (None, Some(n)) => a.push(format!("--filename={n}")),
            (None, None) => {}
        }
        a
    }

    pub fn choose(pick: Pick, title: &str, filters: &[&str], dir: Option<&Path>, name: Option<&str>) -> Vec<PathBuf> {
        let Ok(o) = Command::new("zenity").args(zenity_args(pick, title, filters, dir, name)).stderr(Stdio::null()).output() else { return Vec::new() };
        if !o.status.success() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&o.stdout);
        if pick == Pick::Several {
            return text.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect();
        }
        let path = text.strip_suffix('\n').unwrap_or(&text);
        if path.is_empty() { Vec::new() } else { vec![PathBuf::from(path)] }
    }
}

// Written without a Windows machine at hand: compiles, but has never run.
#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn folder(var: &str) -> Option<PathBuf> {
        std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
    }

    pub fn state_dir() -> Option<PathBuf> {
        folder("LOCALAPPDATA")
    }

    pub fn cache_dir() -> Option<PathBuf> {
        folder("LOCALAPPDATA")
    }

    pub fn data_dir() -> Option<PathBuf> {
        folder("APPDATA")
    }

    pub fn home() -> Option<String> {
        std::env::var("USERPROFILE").ok()
    }

    /// The path in a file:// address (file:///C:/x is C:/x); anything else as
    /// it is.
    pub fn local_path(s: &str) -> &str {
        let Some(p) = s.strip_prefix("file://") else { return s };
        match p.as_bytes() {
            [b'/', d, b':', ..] if d.is_ascii_alphabetic() => &p[1..],
            _ => p,
        }
    }

    /// A program that works for us out of sight: without this, a console
    /// flashes up.
    pub fn helper(name: &str) -> Command {
        let mut c = Command::new(name);
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }

    /// Let what is printed show up in the console we were called from: a
    /// program with a window has none.
    pub fn attach_console() {
        // SAFETY: no pointers; fails where there is no console.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    /// Not by way of a command line: the address comes from a document.
    pub fn open_uri(uri: &str) {
        let wide = |s: &str| s.encode_utf16().filter(|&c| c != 0).chain([0]).collect::<Vec<u16>>();
        let uri = wide(uri);
        std::thread::spawn(move || {
            let verb = wide("open");
            // SAFETY: once for this thread, which ends after the call below.
            // What opens the address may need it.
            unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
            // SAFETY: both strings end in 0 and outlive the call.
            unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), uri.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
        });
    }

    pub fn copy(text: String) {
        if let Ok(mut c) = arboard::Clipboard::new() {
            let _ = c.set_text(text);
        }
    }

    pub fn paste() -> Option<String> {
        let s = arboard::Clipboard::new().ok()?.get_text().ok()?;
        Some(s.replace("\r\n", "\n")).filter(|s| !s.is_empty())
    }

    /// Ends the names of files that made way for a newer version.
    const ASIDE: &str = ".corpeti-old";

    /// Windows does not let go of a file while its contents are mapped, as
    /// those of an open document are, but it can get another name. So the old
    /// one steps aside, and goes once nobody reads it any more.
    pub(super) fn replace(new: &Path, old: &Path) -> io::Result<()> {
        sweep(old);
        let Err(e) = std::fs::rename(new, old) else { return Ok(()) };
        if !old.is_file() {
            return Err(e);
        }
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let mut name = old.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}-{}{ASIDE}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
        let aside = old.with_file_name(name);
        std::fs::rename(old, &aside)?;
        if let Err(e) = std::fs::rename(new, old) {
            std::fs::rename(&aside, old)?;
            return Err(e);
        }
        std::thread::spawn(move || {
            for _ in 0..40 {
                if std::fs::remove_file(&aside).is_ok() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        Ok(())
    }

    /// Delete what earlier versions of this file were left behind. Those still
    /// being read stay.
    fn sweep(path: &Path) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else { return };
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let ours = e.file_name().to_str().and_then(|f| f.strip_prefix(name)?.strip_prefix('.')?.strip_suffix(ASIDE)).is_some_and(|m| {
                m.split_once('-').is_some_and(|(a, b)| [a, b].iter().all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())))
            });
            if ours {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    pub fn choose(pick: Pick, title: &str, filters: &[&str], dir: Option<&Path>, name: Option<&str>) -> Vec<PathBuf> {
        let mut d = rfd::FileDialog::new().set_title(title);
        for f in filters {
            let Some((what, kinds)) = f.split_once(" | ") else { continue };
            let mut ext: Vec<String> = kinds.split(' ').map(|k| k.trim_start_matches("*.").to_ascii_lowercase()).collect();
            ext.dedup();
            d = d.add_filter(what, &ext);
        }
        if let Some(p) = dir.filter(|p| !p.as_os_str().is_empty()) {
            d = d.set_directory(p);
        }
        if let Some(n) = name {
            d = d.set_file_name(n);
        }
        match pick {
            Pick::Open => d.pick_file().into_iter().collect(),
            Pick::Several => d.pick_files().unwrap_or_default(),
            Pick::Folder => d.pick_folder().into_iter().collect(),
            Pick::Save => d.save_file().into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_file_replaces_and_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("corpeti-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.pdf");
        std::fs::write(&f, b"old").unwrap();
        // As an open document does.
        let map = unsafe { memmap2::Mmap::map(&std::fs::File::open(&f).unwrap()) }.unwrap();
        write_file(&f, b"newer").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"newer");
        assert_eq!(&map[..], b"old", "who reads the old one goes on with it");
        drop(map);
        write_file(&f, b"newest").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"newest");
        // The old one may take a moment to go.
        let left = || std::fs::read_dir(&dir).unwrap().count();
        for _ in 0..40 {
            if left() == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(left(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn file_addresses() {
        assert_eq!(local_path("file:///C:/a/b.pdf"), "C:/a/b.pdf");
        assert_eq!(local_path("C:\\a\\b.pdf"), "C:\\a\\b.pdf");
    }

    #[cfg(not(windows))]
    #[test]
    fn dialogs_ask_zenity_as_before() {
        let d = Some(Path::new("/a b"));
        let args = |p, f: &[&str], d, n| sys::zenity_args(p, "T", f, d, n).join("|");
        assert_eq!(args(Pick::Open, &["P | *.pdf"], d, None), "--file-selection|--title=T|--file-filter=P | *.pdf|--filename=/a b/");
        assert_eq!(args(Pick::Several, &[], d, None), "--file-selection|--multiple|--separator=\n|--title=T|--filename=/a b/");
        assert_eq!(args(Pick::Folder, &[], None, None), "--file-selection|--directory|--title=T");
        assert_eq!(args(Pick::Save, &[], d, Some("x.pdf")), "--file-selection|--save|--confirm-overwrite|--title=T|--filename=/a b/x.pdf");
        assert_eq!(args(Pick::Save, &[], None, Some("x.pdf")), "--file-selection|--save|--confirm-overwrite|--title=T|--filename=x.pdf");
        assert_eq!(local_path("file:///a/b.pdf"), "/a/b.pdf");
    }
}
