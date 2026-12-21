//! Cross-window PDF page copy/paste and drag-and-drop handoff via local runtime files.

use corpeti_core::edit::{build_pdf, PageSpec};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CLIP_PREFIX: &str = "corpeti-pages://";

static SEQ: AtomicU64 = AtomicU64::new(1);

fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("corpeti-pages");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

fn prune_old(dir: &Path, prefix: &str, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let s = name.to_str()?;
            if s.starts_with(prefix) && s.ends_with(".pdf") {
                let m = e.metadata().ok()?.modified().ok()?;
                Some((m, e.path()))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(m, _)| *m);
    for (_, p) in files.iter().take(files.len() - keep) {
        let _ = std::fs::remove_file(p);
    }
}

/// Serialize `specs` to a fast local PDF in the runtime dir and return a clipboard token.
pub fn write_clipboard_pages(specs: &[PageSpec]) -> Result<(PathBuf, String), String> {
    let bytes = build_pdf(specs).map_err(|e| e.to_string())?;
    let dir = runtime_dir();
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("clip-{pid}-{seq}.pdf"));
    write_atomic(&path, &bytes).map_err(|e| e.to_string())?;
    prune_old(&dir, &format!("clip-{pid}-"), 8);
    let token = format!("{CLIP_PREFIX}{}", path.display());
    Ok((path, token))
}

/// Parse clipboard text for copied Corpeti pages (`corpeti-pages://...`) or a single `.pdf` path/URI.
pub fn parse_clipboard_pages(text: &str) -> Option<PathBuf> {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix(CLIP_PREFIX) {
        let p = PathBuf::from(rest.trim());
        return p.is_file().then_some(p);
    }
    let stripped = t.strip_prefix("file://").unwrap_or(t);
    if !stripped.contains('\n') {
        let p = PathBuf::from(stripped);
        let is_pdf = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        if is_pdf && p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Publish dragged pages for instant drop into another Corpeti window (and return clipboard token).
pub fn publish_cross_window_drag(specs: &[PageSpec]) -> Result<(PathBuf, String), String> {
    let (path, token) = write_clipboard_pages(specs)?;
    let dir = runtime_dir();
    let pid = std::process::id();
    let ts = now_ms();
    let meta = format!("{pid}\n{ts}\n{}\n{}\n", specs.len(), path.display());
    let _ = write_atomic(&dir.join("drag.meta"), meta.as_bytes());
    Ok((path, token))
}

/// Atomically claim a fresh cross-window page drag published by another Corpeti window.
pub fn claim_cross_window_drag() -> Option<(PathBuf, usize)> {
    let meta_path = runtime_dir().join("drag.meta");
    let text = std::fs::read_to_string(&meta_path).ok()?;
    let mut lines = text.lines();
    let src_pid: u32 = lines.next()?.parse().ok()?;
    let ts: u128 = lines.next()?.parse().ok()?;
    let count: usize = lines.next()?.parse().ok()?;
    let pdf_path = PathBuf::from(lines.next()?);
    if src_pid == std::process::id() {
        return None;
    }
    let age = now_ms().saturating_sub(ts);
    if age > 2500 {
        let _ = std::fs::remove_file(&meta_path);
        return None;
    }
    if !pdf_path.is_file() {
        let _ = std::fs::remove_file(&meta_path);
        return None;
    }
    // Only one receiving window wins the removal race.
    std::fs::remove_file(&meta_path).ok()?;
    Some((pdf_path, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clipboard_page_token() {
        let dir = runtime_dir();
        let f = dir.join(format!("test-clip-{}.pdf", std::process::id()));
        std::fs::write(&f, b"%PDF-1.7\n").unwrap();
        let tok = format!("{CLIP_PREFIX}{}", f.display());
        assert_eq!(parse_clipboard_pages(&tok), Some(f.clone()));
        assert_eq!(parse_clipboard_pages(&format!("file://{}", f.display())), Some(f.clone()));
        assert_eq!(parse_clipboard_pages("ordinary text"), None);
        let _ = std::fs::remove_file(&f);
    }
}
