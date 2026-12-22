//! Native DjVu document reader powered by dynamically loaded `libdjvulibre.so.21`.
//!
//! Zero link-time dependency: loads `libdjvulibre` on demand via `dlopen` when
//! opening `.djvu` / `.djv` files, providing full JB2/IW44/FG44/BG44 page
//! rendering, bookmark outlines, and searchable/selectable hidden text layers.

use corpeti_core::text::{PageText, TextChar};
use parking_lot::Mutex;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::Path;
use std::sync::{Arc, OnceLock};

// ------------------------------------------------------------------ dlopen FFI

#[cfg(unix)]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[cfg(unix)]
const RTLD_LAZY: c_int = 1;

// ------------------------------------------------------------ DjVuLibre C ABI

type ContextPtr = *mut c_void;
type DocPtr = *mut c_void;
type PagePtr = *mut c_void;
type JobPtr = *mut c_void;
type FormatPtr = *mut c_void;
type MiniExp = usize;

const MINIEXP_NIL: MiniExp = 0;
const MINIEXP_DUMMY: MiniExp = 2;

/// `ddjvu_status_t` enum values (stable ABI since DjVuLibre 3.5.14).
const DDJVU_JOB_OK: c_int = 2;

/// `ddjvu_format_style_t` -> `DDJVU_FORMAT_RGB24 = 1` (0=BGR24, 1=RGB24).
const DDJVU_FORMAT_RGB24: c_int = 1;
/// `ddjvu_render_mode_t` -> `DDJVU_RENDER_COLOR = 0`.
const DDJVU_RENDER_COLOR: c_int = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DdjvuRect {
    x: c_int,
    y: c_int,
    w: c_uint,
    h: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DdjvuPageInfo {
    width: c_int,
    height: c_int,
    dpi: c_int,
    rotation: c_int,
    version: c_int,
}

struct DjvuApi {
    context_create: unsafe extern "C" fn(*const c_char) -> ContextPtr,
    context_release: unsafe extern "C" fn(ContextPtr),
    message_wait: unsafe extern "C" fn(ContextPtr) -> *const c_void,
    message_peek: unsafe extern "C" fn(ContextPtr) -> *const c_void,
    message_pop: unsafe extern "C" fn(ContextPtr),
    job_status: unsafe extern "C" fn(JobPtr) -> c_int,
    job_release: unsafe extern "C" fn(JobPtr),
    doc_create_by_filename_utf8: unsafe extern "C" fn(ContextPtr, *const c_char, c_int) -> DocPtr,
    doc_job: unsafe extern "C" fn(DocPtr) -> JobPtr,
    doc_get_pagenum: unsafe extern "C" fn(DocPtr) -> c_int,
    doc_get_pageinfo_imp: unsafe extern "C" fn(DocPtr, c_int, *mut DdjvuPageInfo, c_uint) -> c_int,
    doc_get_outline: unsafe extern "C" fn(DocPtr) -> MiniExp,
    doc_get_pagetext: unsafe extern "C" fn(DocPtr, c_int, *const c_char) -> MiniExp,
    miniexp_release: unsafe extern "C" fn(DocPtr, MiniExp),
    page_create_by_pageno: unsafe extern "C" fn(DocPtr, c_int) -> PagePtr,
    page_job: unsafe extern "C" fn(PagePtr) -> JobPtr,
    page_get_width: unsafe extern "C" fn(PagePtr) -> c_int,
    page_get_height: unsafe extern "C" fn(PagePtr) -> c_int,
    page_get_resolution: unsafe extern "C" fn(PagePtr) -> c_int,
    page_set_rotation: unsafe extern "C" fn(PagePtr, c_int),
    page_render: unsafe extern "C" fn(
        PagePtr,
        c_int,
        *const DdjvuRect,
        *const DdjvuRect,
        FormatPtr,
        usize,
        *mut u8,
    ) -> c_int,
    format_create: unsafe extern "C" fn(c_int, c_int, *const c_uint) -> FormatPtr,
    format_set_row_order: unsafe extern "C" fn(FormatPtr, c_int),
    format_set_y_direction: unsafe extern "C" fn(FormatPtr, c_int),
    format_release: unsafe extern "C" fn(FormatPtr),
    miniexp_length: unsafe extern "C" fn(MiniExp) -> c_int,
    miniexp_nth: unsafe extern "C" fn(c_int, MiniExp) -> MiniExp,
    miniexp_to_name: unsafe extern "C" fn(MiniExp) -> *const c_char,
    miniexp_stringp: unsafe extern "C" fn(MiniExp) -> c_int,
    miniexp_to_str: unsafe extern "C" fn(MiniExp) -> *const c_char,
}

// SAFETY: DjvuApi only stores resolved C function pointers from a loaded shared library.
unsafe impl Send for DjvuApi {}
unsafe impl Sync for DjvuApi {}

fn load_api() -> Result<&'static DjvuApi, String> {
    static API: OnceLock<Result<DjvuApi, String>> = OnceLock::new();
    let res = API.get_or_init(|| {
        #[cfg(not(unix))]
        {
            return Err("DjVu requires libdjvulibre on Unix/Linux".into());
        }
        #[cfg(unix)]
        unsafe {
            let candidates = [
                c"libdjvulibre.so.21",
                c"libdjvulibre.so",
                c"/usr/lib64/libdjvulibre.so.21",
                c"/usr/lib/x86_64-linux-gnu/libdjvulibre.so.21",
                c"/usr/lib/aarch64-linux-gnu/libdjvulibre.so.21",
                c"/usr/lib/libdjvulibre.so.21",
            ];
            let mut handle = std::ptr::null_mut();
            for name in candidates {
                handle = dlopen(name.as_ptr(), RTLD_LAZY);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err("libdjvulibre.so.21 not found (install djvulibre to view DjVu files)".into());
            }
            macro_rules! sym {
                ($name:literal) => {{
                    let p = dlsym(handle, concat!($name, "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        return Err(format!("libdjvulibre missing symbol {}", $name));
                    }
                    std::mem::transmute(p)
                }};
            }
            Ok(DjvuApi {
                context_create: sym!("ddjvu_context_create"),
                context_release: sym!("ddjvu_context_release"),
                message_wait: sym!("ddjvu_message_wait"),
                message_peek: sym!("ddjvu_message_peek"),
                message_pop: sym!("ddjvu_message_pop"),
                job_status: sym!("ddjvu_job_status"),
                job_release: sym!("ddjvu_job_release"),
                doc_create_by_filename_utf8: sym!("ddjvu_document_create_by_filename_utf8"),
                doc_job: sym!("ddjvu_document_job"),
                doc_get_pagenum: sym!("ddjvu_document_get_pagenum"),
                doc_get_pageinfo_imp: sym!("ddjvu_document_get_pageinfo_imp"),
                doc_get_outline: sym!("ddjvu_document_get_outline"),
                doc_get_pagetext: sym!("ddjvu_document_get_pagetext"),
                miniexp_release: sym!("ddjvu_miniexp_release"),
                page_create_by_pageno: sym!("ddjvu_page_create_by_pageno"),
                page_job: sym!("ddjvu_page_job"),
                page_get_width: sym!("ddjvu_page_get_width"),
                page_get_height: sym!("ddjvu_page_get_height"),
                page_get_resolution: sym!("ddjvu_page_get_resolution"),
                page_set_rotation: sym!("ddjvu_page_set_rotation"),
                page_render: sym!("ddjvu_page_render"),
                format_create: sym!("ddjvu_format_create"),
                format_set_row_order: sym!("ddjvu_format_set_row_order"),
                format_set_y_direction: sym!("ddjvu_format_set_y_direction"),
                format_release: sym!("ddjvu_format_release"),
                miniexp_length: sym!("miniexp_length"),
                miniexp_nth: sym!("miniexp_nth"),
                miniexp_to_name: sym!("miniexp_to_name"),
                miniexp_stringp: sym!("miniexp_stringp"),
                miniexp_to_str: sym!("miniexp_to_str"),
            })
        }
    });
    res.as_ref().map_err(Clone::clone)
}

#[inline]
fn is_djvu_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "djvu" | "djv"))
}

/// Returns true if `path` has a `.djvu`/`.djv` extension or starts with the `AT&TFORM` DjVu magic.
pub fn is_djvu_file(path: &Path) -> bool {
    if is_djvu_ext(path) {
        return true;
    }
    if let Ok(mut f) = std::fs::File::open(path) {
        use std::io::Read;
        let mut head = [0u8; 8];
        if f.read_exact(&mut head).is_ok() && &head == b"AT&TFORM" {
            return true;
        }
    }
    false
}

/// One bookmark entry parsed from a DjVu outline tree.
#[derive(Clone, Debug)]
pub struct DjvuOutline {
    pub title: String,
    pub level: usize,
    /// 0-based page index (if resolvable).
    pub page: Option<usize>,
}

struct Inner {
    api: &'static DjvuApi,
    ctx: ContextPtr,
    doc: DocPtr,
    fmt: FormatPtr,
    pages: usize,
    sizes_pt: Vec<Option<(f64, f64)>>,
}

// SAFETY: Inner is only ever accessed through `Mutex<Inner>` inside `DjvuDoc`.
unsafe impl Send for Inner {}

impl Drop for Inner {
    fn drop(&mut self) {
        unsafe {
            (self.api.format_release)(self.fmt);
            let job = (self.api.doc_job)(self.doc);
            (self.api.job_release)(job);
            (self.api.context_release)(self.ctx);
        }
    }
}

impl Inner {
    fn drain_messages(&self) {
        unsafe {
            while !(self.api.message_peek)(self.ctx).is_null() {
                (self.api.message_pop)(self.ctx);
            }
        }
    }

    fn wait_job(&self, job: JobPtr) -> bool {
        unsafe {
            loop {
                let st = (self.api.job_status)(job);
                if st >= DDJVU_JOB_OK {
                    self.drain_messages();
                    return st == DDJVU_JOB_OK;
                }
                let msg = (self.api.message_wait)(self.ctx);
                if !msg.is_null() {
                    (self.api.message_pop)(self.ctx);
                }
            }
        }
    }

    fn page_size_pt_locked(&mut self, page: usize) -> (f64, f64) {
        if let Some(Some(sz)) = self.sizes_pt.get(page) {
            return *sz;
        }
        let mut info = DdjvuPageInfo::default();
        let sz = unsafe {
            let mut st = (self.api.doc_get_pageinfo_imp)(
                self.doc,
                page as c_int,
                &mut info,
                std::mem::size_of::<DdjvuPageInfo>() as c_uint,
            );
            let mut spins = 0;
            while st < DDJVU_JOB_OK && spins < 200 {
                let msg = (self.api.message_wait)(self.ctx);
                if !msg.is_null() {
                    (self.api.message_pop)(self.ctx);
                }
                st = (self.api.doc_get_pageinfo_imp)(
                    self.doc,
                    page as c_int,
                    &mut info,
                    std::mem::size_of::<DdjvuPageInfo>() as c_uint,
                );
                spins += 1;
            }
            if st == DDJVU_JOB_OK && info.width > 0 && info.height > 0 {
                let dpi = if info.dpi > 10 { info.dpi as f64 } else { 300.0 };
                let (w, h) = (info.width as f64 / dpi * 72.0, info.height as f64 / dpi * 72.0);
                if info.rotation % 180 == 90 { (h, w) } else { (w, h) }
            } else {
                (612.0, 792.0)
            }
        };
        if let Some(slot) = self.sizes_pt.get_mut(page) {
            *slot = Some(sz);
        }
        sz
    }
}

pub struct DjvuDoc {
    inner: Mutex<Inner>,
    count: usize,
}

impl DjvuDoc {
    pub fn open(path: &Path) -> Result<Arc<Self>, String> {
        let api = load_api()?;
        let path_str = path.to_str().ok_or_else(|| "non-UTF-8 DjVu path".to_string())?;
        let c_path = CString::new(path_str).map_err(|_| "invalid NUL in path".to_string())?;
        unsafe {
            let ctx = (api.context_create)(c"corpeti-pdf".as_ptr());
            if ctx.is_null() {
                return Err("failed to initialize DjVu context".into());
            }
            let doc = (api.doc_create_by_filename_utf8)(ctx, c_path.as_ptr(), 1);
            if doc.is_null() {
                (api.context_release)(ctx);
                return Err("could not open DjVu file".into());
            }
            let fmt = (api.format_create)(DDJVU_FORMAT_RGB24, 0, std::ptr::null());
            if fmt.is_null() {
                (api.job_release)((api.doc_job)(doc));
                (api.context_release)(ctx);
                return Err("failed to create DjVu pixel format".into());
            }
            (api.format_set_row_order)(fmt, 1); // top-to-bottom
            (api.format_set_y_direction)(fmt, 1); // top-to-bottom

            let inner = Inner { api, ctx, doc, fmt, pages: 0, sizes_pt: Vec::new() };
            let job = (api.doc_job)(doc);
            if !inner.wait_job(job) {
                return Err("failed to decode DjVu document header".into());
            }
            let n = (api.doc_get_pagenum)(doc);
            if n <= 0 {
                return Err("DjVu document contains no pages".into());
            }
            let count = n as usize;
            let mut inner = inner;
            inner.pages = count;
            inner.sizes_pt = vec![None; count];
            Ok(Arc::new(DjvuDoc { inner: Mutex::new(inner), count }))
        }
    }

    pub fn page_count(&self) -> usize {
        self.count
    }

    pub fn page_size_pt(&self, page: usize) -> (f64, f64) {
        self.inner.lock().page_size_pt_locked(page)
    }

    /// Render a page (or sub-rectangle `part = [x, y, w, h]` in pixels of the scaled page)
    /// into `0x00RRGGBB` pixels, returning `(pixels, (full_w, full_h))`.
    pub fn render_page(
        &self,
        page: usize,
        scale: f64,
        part: [i32; 4],
        rotate_delta: i32,
    ) -> Option<(Vec<u32>, (i32, i32))> {
        let mut inner = self.inner.lock();
        if page >= inner.pages {
            return None;
        }
        let (pw, ph) = inner.page_size_pt_locked(page);
        let rot_swaps = rotate_delta.rem_euclid(180) == 90;
        let (eff_w, eff_h) = if rot_swaps { (ph, pw) } else { (pw, ph) };
        let full_w = (eff_w * scale).round().max(1.0) as i32;
        let full_h = (eff_h * scale).round().max(1.0) as i32;

        let req = if part[2] > 0 && part[3] > 0 { part } else { [0, 0, full_w, full_h] };
        let rx = req[0].clamp(0, full_w.saturating_sub(1));
        let ry = req[1].clamp(0, full_h.saturating_sub(1));
        let rw = req[2].clamp(1, (full_w - rx).max(1));
        let rh = req[3].clamp(1, (full_h - ry).max(1));

        let api = inner.api;
        unsafe {
            let pg = (api.page_create_by_pageno)(inner.doc, page as c_int);
            if pg.is_null() {
                return None;
            }
            let pjob = (api.page_job)(pg);
            let ok = inner.wait_job(pjob);
            if !ok {
                (api.job_release)(pjob);
                return None;
            }
            // DjVu rotation is counter-clockwise: 0=0°, 1=90°CCW, 2=180°, 3=270°CCW (90°CW)
            let ccw = match rotate_delta.rem_euclid(360) {
                90 => 3,
                180 => 2,
                270 => 1,
                _ => 0,
            };
            if ccw != 0 {
                (api.page_set_rotation)(pg, ccw);
            }

            let prect = DdjvuRect { x: 0, y: 0, w: full_w as c_uint, h: full_h as c_uint };
            let rrect = DdjvuRect { x: rx, y: ry, w: rw as c_uint, h: rh as c_uint };
            let stride = (rw as usize) * 3;
            let mut rgb = vec![255u8; stride * (rh as usize)];
            let _ = (api.page_render)(
                pg,
                DDJVU_RENDER_COLOR,
                &prect,
                &rrect,
                inner.fmt,
                stride,
                rgb.as_mut_ptr(),
            );
            (api.job_release)(pjob);

            let mut out = Vec::with_capacity((rw as usize) * (rh as usize));
            for c in rgb.chunks_exact(3) {
                out.push(((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32));
            }
            Some((out, (full_w, full_h)))
        }
    }

    /// Rasterize a DjVu page at ~150 DPI into an in-memory 1-page PDF `Document` so annotated
    /// or reorganized DjVu documents can be exported/saved as standard PDFs.
    pub fn page_as_pdf_doc(&self, page: usize) -> Option<Arc<corpeti_core::Document>> {
        let (pw, ph) = self.page_size_pt(page);
        let max_dim = pw.max(ph).max(1.0);
        let scale = (150.0f64 / 72.0).min(2200.0 / max_dim).max(0.5);
        let w = (pw * scale).round().max(1.0) as i32;
        let h = (ph * scale).round().max(1.0) as i32;
        let (px, (rw, rh)) = self.render_page(page, scale, [0, 0, w, h], 0)?;
        let mut rgb = Vec::with_capacity(px.len() * 3);
        for &c in &px {
            rgb.push(((c >> 16) & 0xff) as u8);
            rgb.push(((c >> 8) & 0xff) as u8);
            rgb.push((c & 0xff) as u8);
        }
        corpeti_core::edit::pdf_from_rgb_image(pw, ph, rw as u32, rh as u32, &rgb).ok()
    }

    /// Extract bookmark outline tree from the DjVu document.
    pub fn outline(&self) -> Vec<DjvuOutline> {
        let inner = self.inner.lock();
        let api = inner.api;
        unsafe {
            let mut exp = (api.doc_get_outline)(inner.doc);
            let mut spins = 0;
            while exp == MINIEXP_DUMMY && spins < 200 {
                let msg = (api.message_wait)(inner.ctx);
                if !msg.is_null() {
                    (api.message_pop)(inner.ctx);
                }
                exp = (api.doc_get_outline)(inner.doc);
                spins += 1;
            }
            if exp == MINIEXP_NIL || exp == MINIEXP_DUMMY {
                return Vec::new();
            }
            let mut out = Vec::new();
            parse_outline_list(api, exp, 0, true, &mut out);
            (api.miniexp_release)(inner.doc, exp);
            out
        }
    }

    /// Extract the hidden DjVu text layer with bounding boxes in PDF page points (origin top-left).
    pub fn page_text(&self, page: usize) -> PageText {
        let mut inner = self.inner.lock();
        if page >= inner.pages {
            return PageText::default();
        }
        let (pw, ph) = inner.page_size_pt_locked(page);
        let api = inner.api;
        unsafe {
            // Query page pixel dimensions so we convert pixel coords -> 72 DPI points accurately
            let pg = (api.page_create_by_pageno)(inner.doc, page as c_int);
            let (px_w, px_h) = if !pg.is_null() {
                let pjob = (api.page_job)(pg);
                let ok = inner.wait_job(pjob);
                let dims = if ok {
                    let w = (api.page_get_width)(pg).max(1) as f64;
                    let h = (api.page_get_height)(pg).max(1) as f64;
                    let _ = (api.page_get_resolution)(pg);
                    (w, h)
                } else {
                    (pw / 72.0 * 300.0, ph / 72.0 * 300.0)
                };
                (api.job_release)(pjob);
                dims
            } else {
                (pw / 72.0 * 300.0, ph / 72.0 * 300.0)
            };

            let mut exp = (api.doc_get_pagetext)(inner.doc, page as c_int, c"word".as_ptr());
            let mut spins = 0;
            while exp == MINIEXP_DUMMY && spins < 200 {
                let msg = (api.message_wait)(inner.ctx);
                if !msg.is_null() {
                    (api.message_pop)(inner.ctx);
                }
                exp = (api.doc_get_pagetext)(inner.doc, page as c_int, c"word".as_ptr());
                spins += 1;
            }
            if exp == MINIEXP_NIL || exp == MINIEXP_DUMMY {
                return PageText::default();
            }
            let mut pt = PageText::default();
            let mut line_no = 0u32;
            let sx = pw / px_w.max(1.0);
            let sy = ph / px_h.max(1.0);
            walk_text_exp(api, exp, ph, sx, sy, &mut pt, &mut line_no);
            (api.miniexp_release)(inner.doc, exp);
            pt
        }
    }
}

unsafe fn miniexp_int(e: MiniExp) -> Option<i64> {
    ((e & 3) == 3).then_some((e as isize >> 2) as i64)
}

unsafe fn miniexp_str(api: &DjvuApi, e: MiniExp) -> Option<String> {
    if e == MINIEXP_NIL || e == MINIEXP_DUMMY || (api.miniexp_stringp)(e) == 0 {
        return None;
    }
    let p = (api.miniexp_to_str)(e);
    if p.is_null() {
        return None;
    }
    Some(CStr::from_ptr(p).to_string_lossy().into_owned())
}

unsafe fn miniexp_sym(api: &DjvuApi, e: MiniExp) -> Option<&'static str> {
    if e == MINIEXP_NIL || e == MINIEXP_DUMMY || (e & 3) != 2 {
        return None;
    }
    let p = (api.miniexp_to_name)(e);
    if p.is_null() {
        return None;
    }
    CStr::from_ptr(p).to_str().ok()
}

unsafe fn parse_outline_list(
    api: &DjvuApi,
    list: MiniExp,
    level: usize,
    is_root: bool,
    out: &mut Vec<DjvuOutline>,
) {
    let len = (api.miniexp_length)(list);
    if len <= 0 {
        return;
    }
    let start = if is_root && miniexp_sym(api, (api.miniexp_nth)(0, list)) == Some("bookmarks") { 1 } else { 0 };
    for i in start..len {
        let item = (api.miniexp_nth)(i, list);
        let ilen = (api.miniexp_length)(item);
        if ilen < 2 {
            continue;
        }
        let Some(title) = miniexp_str(api, (api.miniexp_nth)(0, item)) else { continue };
        let url = miniexp_str(api, (api.miniexp_nth)(1, item)).unwrap_or_default();
        let page = url
            .trim()
            .strip_prefix('#')
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1));
        out.push(DjvuOutline {
            title: title.split_whitespace().collect::<Vec<_>>().join(" "),
            level,
            page,
        });
        // Remaining items (index >= 2) are child bookmark entries
        for c in 2..ilen {
            let child = (api.miniexp_nth)(c, item);
            let clen = (api.miniexp_length)(child);
            if clen >= 2 {
                let mut wrapper = Vec::new();
                parse_outline_entry(api, child, level + 1, &mut wrapper);
                out.extend(wrapper);
            }
        }
    }
}

unsafe fn parse_outline_entry(api: &DjvuApi, item: MiniExp, level: usize, out: &mut Vec<DjvuOutline>) {
    let ilen = (api.miniexp_length)(item);
    if ilen < 2 {
        return;
    }
    let Some(title) = miniexp_str(api, (api.miniexp_nth)(0, item)) else { return };
    let url = miniexp_str(api, (api.miniexp_nth)(1, item)).unwrap_or_default();
    let page = url
        .trim()
        .strip_prefix('#')
        .and_then(|s| s.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1));
    out.push(DjvuOutline {
        title: title.split_whitespace().collect::<Vec<_>>().join(" "),
        level,
        page,
    });
    for c in 2..ilen {
        parse_outline_entry(api, (api.miniexp_nth)(c, item), level + 1, out);
    }
}

unsafe fn node_box(api: &DjvuApi, exp: MiniExp) -> Option<(&'static str, i64, i64, i64, i64)> {
    if (api.miniexp_length)(exp) < 6 {
        return None;
    }
    let kind = miniexp_sym(api, (api.miniexp_nth)(0, exp)).unwrap_or("");
    let xmin = miniexp_int((api.miniexp_nth)(1, exp))?;
    let ymin = miniexp_int((api.miniexp_nth)(2, exp))?;
    let xmax = miniexp_int((api.miniexp_nth)(3, exp))?;
    let ymax = miniexp_int((api.miniexp_nth)(4, exp))?;
    Some((kind, xmin, ymin, xmax, ymax))
}

unsafe fn walk_text_exp(
    api: &DjvuApi,
    exp: MiniExp,
    page_h_pt: f64,
    sx: f64,
    sy: f64,
    out: &mut PageText,
    line_no: &mut u32,
) {
    let len = (api.miniexp_length)(exp);
    if len < 6 {
        return;
    }
    let kind = miniexp_sym(api, (api.miniexp_nth)(0, exp)).unwrap_or("");
    if kind == "word" {
        let Some(xmin) = miniexp_int((api.miniexp_nth)(1, exp)) else { return };
        let Some(ymin) = miniexp_int((api.miniexp_nth)(2, exp)) else { return };
        let Some(xmax) = miniexp_int((api.miniexp_nth)(3, exp)) else { return };
        let Some(ymax) = miniexp_int((api.miniexp_nth)(4, exp)) else { return };
        let Some(word) = miniexp_str(api, (api.miniexp_nth)(5, exp)) else { return };
        if word.is_empty() {
            return;
        }
        // Separate adjacent words on the same line with a space
        if !out.text.is_empty() && !out.text.ends_with([' ', '\n']) {
            out.text.push(' ');
        }
        let x0 = (xmin as f64 * sx) as f32;
        let x1 = (xmax as f64 * sx).max(xmin as f64 * sx + 1.0) as f32;
        let top = (page_h_pt - ymax as f64 * sy) as f32;
        let bot = (page_h_pt - ymin as f64 * sy).max(top as f64 + 1.0) as f32;
        let nchars = word.chars().count().max(1) as f32;
        let cw = (x1 - x0) / nchars;
        for (i, ch) in word.chars().enumerate() {
            let at = out.text.len() as u32;
            out.text.push(ch);
            out.chars.push(TextChar {
                at,
                line: *line_no,
                rect: [x0 + cw * i as f32, top, x0 + cw * (i + 1) as f32, bot],
            });
        }
        return;
    }

    // Collect children and normalize their visual reading order (many DjVu OCR/text layers store
    // lines bottom-to-top in DjVu's bottom-left coordinate space, which would invert multi-line selection).
    let mut children: Vec<(MiniExp, &'static str, i64, i64, i64, i64)> = Vec::with_capacity((len - 5).max(0) as usize);
    for i in 5..len {
        let child = (api.miniexp_nth)(i, exp);
        if let Some((ck, x0, y0, x1, y1)) = node_box(api, child) {
            children.push((child, ck, x0, y0, x1, y1));
        }
    }
    if kind == "line" || (!children.is_empty() && children.iter().all(|c| c.1 == "column")) {
        // Words within a line (and columns within a page) read left-to-right.
        children.sort_by_key(|c| (c.2, -c.5));
    } else if children.len() > 1 {
        // Lines/paragraphs/regions read top-to-bottom (higher DjVu y = closer to top of page).
        children.sort_by_key(|c| (-(c.3 + c.5), c.2));
        // Within any visually overlapping horizontal row, sort left-to-right.
        let mut i = 0;
        while i < children.len() {
            let mut j = i + 1;
            let (mut row_y0, mut row_y1) = (children[i].3, children[i].5);
            while j < children.len() {
                let (cy0, cy1) = (children[j].3, children[j].5);
                let overlap = row_y1.min(cy1) - row_y0.max(cy0);
                let min_h = (row_y1 - row_y0).min(cy1 - cy0).max(1);
                if overlap * 2 > min_h {
                    row_y0 = row_y0.min(cy0);
                    row_y1 = row_y1.max(cy1);
                    j += 1;
                } else {
                    break;
                }
            }
            if j - i > 1 {
                children[i..j].sort_by_key(|c| c.2);
            }
            i = j;
        }
    }

    let is_line = matches!(kind, "line" | "para" | "region");
    let before = out.chars.len();
    for (child, ..) in children {
        walk_text_exp(api, child, page_h_pt, sx, sy, out, line_no);
    }
    if is_line && out.chars.len() > before {
        if !out.text.ends_with('\n') {
            out.text.push('\n');
        }
        *line_no += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid single-page DjVu file (AT&TFORM..DJVU with INFO + TXTa chunks)
    /// so we can test `DjvuDoc::open`, page size, rendering, and hidden text extraction offline.
    fn minimal_djvu_bytes() -> Vec<u8> {
        // INFO chunk: width(2 BE) height(2 BE) minor(1) major(1) dpi_le(2) gamma(1) flags(1)
        // DjVu version 24 (0.24): minor=24, major=0 -> wait, libdjvulibre expects major=0, minor=24 (byte 4=24, byte 5=0) OR let's check both!
        let mut info = Vec::new();
        info.extend_from_slice(&600u16.to_be_bytes()); // width = 600 px
        info.extend_from_slice(&800u16.to_be_bytes()); // height = 800 px
        info.push(24); // minor version
        info.push(0); // major version
        info.extend_from_slice(&300u16.to_le_bytes()); // 300 dpi -> 144 x 192 pt
        info.push(22); // gamma 2.2
        info.push(1); // flags: rotation 0 (1 = 0 deg)

        // TXTa chunk: text_len(3 BE) + text + version(1) + zone tree
        // DjVuText::Zone::decode: type(1), x(2), y(2), w(2), h(2), text_start_delta(2), text_len(3), nchildren(3)
        let text = b"Hello DjVu";
        let mut txta = Vec::new();
        txta.extend_from_slice(&[0, 0, text.len() as u8]);
        txta.extend_from_slice(text);
        txta.push(1); // version 1
        let push_zone = |dst: &mut Vec<u8>, zt: u8, x: i16, y: i16, w: i16, h: i16, ts: i16, tl: u8, nc: u8| {
            dst.push(zt);
            for v in [x, y, w, h, ts] {
                dst.extend_from_slice(&((v as i32 + 0x8000) as u16).to_be_bytes());
            }
            dst.extend_from_slice(&[0, 0, tl, 0, 0, nc]);
        };
        push_zone(&mut txta, 1, 0, 0, 600, 800, 0, 10, 1); // page
        push_zone(&mut txta, 5, 40, 60, 200, 40, 0, 10, 2); // line (y relative to parent top)
        push_zone(&mut txta, 6, 0, 0, 90, 40, 0, 5, 0); // "Hello"
        push_zone(&mut txta, 6, 10, 0, 80, 40, 1, 4, 0); // "DjVu"

        let mut body = Vec::new();
        body.extend_from_slice(b"DJVU");
        let push_chunk = |dst: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]| {
            dst.extend_from_slice(tag);
            dst.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            dst.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                dst.push(0);
            }
        };
        push_chunk(&mut body, b"INFO", &info);
        push_chunk(&mut body, b"TXTa", &txta);

        let mut file = Vec::new();
        file.extend_from_slice(b"AT&TFORM");
        file.extend_from_slice(&(body.len() as u32).to_be_bytes());
        file.extend_from_slice(&body);
        file
    }

    #[test]
    fn opens_renders_and_extracts_text_from_djvu() {
        let p = std::env::temp_dir().join("corpeti_test_sample.djvu");
        std::fs::write(&p, minimal_djvu_bytes()).unwrap();
        let doc = DjvuDoc::open(&p).expect("libdjvulibre should open valid minimal DjVu");
        assert_eq!(doc.page_count(), 1);
        let (w, h) = doc.page_size_pt(0);
        assert!((w - 144.0).abs() < 1.0 && (h - 192.0).abs() < 1.0, "got ({w}, {h})");
        let (px, (fw, fh)) = doc.render_page(0, 1.0, [0, 0, 0, 0], 0).expect("render page 0");
        assert_eq!((fw, fh), (144, 192));
        assert_eq!(px.len(), (fw * fh) as usize);
        let pt = doc.page_text(0);
        let pdf_doc = doc.page_as_pdf_doc(0).expect("DjVu page should export to 1-page PDF");
        assert_eq!(pdf_doc.pages.count(), 1);
        drop(doc);
        let _ = std::fs::remove_file(&p);
        assert!(pt.text.contains("Hello") && pt.text.contains("DjVu"), "text was: {:?}", pt.text);
        assert!(!pt.chars.is_empty());

        // If the real multi-page Wikimedia DjVu sample is present, verify its bottom-up OCR lines
        // are normalized to strict top-to-bottom visual reading order (fixes backwards multi-line selection).
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/example_3pages.djvu");
        if sample.exists() {
            let sdoc = DjvuDoc::open(&sample).expect("open example_3pages.djvu");
            let p2 = sdoc.page_text(sdoc.page_count() - 1);
            let mut prev_line = None;
            let mut prev_top = -1.0f32;
            for ch in &p2.chars {
                if prev_line != Some(ch.line) {
                    assert!(
                        ch.rect[1] + 2.0 >= prev_top,
                        "DjVu lines must be in top-to-bottom order: line {} top={} < prev_top={}",
                        ch.line,
                        ch.rect[1],
                        prev_top
                    );
                    prev_line = Some(ch.line);
                    prev_top = ch.rect[1];
                }
            }
            assert!(prev_line.unwrap_or(0) >= 10, "expected multi-line page text on final page");
        }
    }
}
