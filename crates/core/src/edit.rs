//! Pure-Rust lossless PDF page assembly: merge, split, extract, reorder,
//! duplicate, delete, and rotate pages without re-encoding streams or images.

use crate::annot::{
    apply_form_update, build_annotation_object, build_flattened_signature, Annotation, BuiltStream, FormUpdate,
};
use crate::crypt::{EncryptConfig, Encryptor};
use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::hash::HashMap;
use crate::nav::{self, Target};
use crate::object::{Dict, Name, ObjRef, Object, Stream};
use crate::security::{is_dct_stream, strip_jpeg_metadata};
use crate::stamp::{build_header_footer_ops, build_watermark_ops, HeaderFooterConfig, WatermarkConfig};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;

/// Advanced save/export options: encryption, metadata scrubbing, stream optimization,
/// object deduplication, image downsampling, watermarks, and headers/footers.
#[derive(Clone, Debug, Default)]
pub struct WriteOptions {
    pub encrypt: Option<EncryptConfig>,
    pub strip_metadata: bool,
    pub strip_exif: bool,
    pub recompress_streams: bool,
    pub dedup_objects: bool,
    /// Optional maximum effective image dimension target (e.g. `Some(150)` DPI -> cap ~1600 px).
    pub downsample_dpi: Option<u32>,
    pub watermark: Option<WatermarkConfig>,
    pub header_footer: Option<HeaderFooterConfig>,
}

/// Statistics produced by `write_pages_with_options` / `build_pdf_with_options`.
#[derive(Clone, Debug, Default)]
pub struct OptimizeStats {
    pub output_bytes: usize,
    pub objects_deduped: usize,
    pub streams_recompressed: usize,
    pub images_downsampled: usize,
    pub exif_stripped: usize,
}

/// One output page to write into a new PDF document.
#[derive(Clone)]
pub struct PageSpec {
    pub doc: Arc<Document>,
    /// 0-based page index in `doc`.
    pub page: usize,
    /// Additional clockwise rotation in degrees (normalized to 0, 90, 180, 270).
    pub rotate_delta: i32,
    /// New ISO PDF annotations (highlights, notes, ink, shapes, signatures) to add to this page.
    pub annotations: Vec<Annotation>,
    /// Updated AcroForm widget field values on this page.
    pub form_updates: Vec<FormUpdate>,
}

impl PageSpec {
    pub fn new(doc: Arc<Document>, page: usize) -> Self {
        PageSpec { doc, page, rotate_delta: 0, annotations: Vec::new(), form_updates: Vec::new() }
    }

    pub fn rotated(doc: Arc<Document>, page: usize, rotate_delta: i32) -> Self {
        PageSpec {
            doc,
            page,
            rotate_delta: rotate_delta.rem_euclid(360),
            annotations: Vec::new(),
            form_updates: Vec::new(),
        }
    }
}

/// Assemble `specs` into a self-contained PDF 1.7 byte buffer.
///
/// Shared indirect objects (fonts, images, XObjects, color spaces) are copied
/// once per source document, raw compressed streams are preserved verbatim
/// without quality loss, and inherited page attributes (`/MediaBox`, `/CropBox`,
/// `/Resources`, `/Rotate`) are materialized on each output page.
pub fn write_pages(specs: &[PageSpec], out: &mut Vec<u8>) -> Result<()> {
    let _ = write_pages_with_options(specs, &WriteOptions::default(), out)?;
    Ok(())
}

/// Assemble `specs` into a self-contained PDF 1.7 byte buffer applying optional encryption,
/// metadata scrubbing, stream recompression, object deduplication, image downsampling,
/// watermarks, and headers/footers.
pub fn write_pages_with_options(
    specs: &[PageSpec],
    opts: &WriteOptions,
    out: &mut Vec<u8>,
) -> Result<OptimizeStats> {
    if specs.is_empty() {
        return Err(Error::Syntax("cannot write a PDF with zero pages"));
    }
    let mut stats = OptimizeStats::default();

    // Reserve:
    //   1 0 R -> /Catalog
    //   2 0 R -> /Pages
    //   3 .. 3 + specs.len() -> /Page objects
    let mut copier = Copier::new(3 + specs.len() as u32);
    let mut page_objs: Vec<(u32, Object)> = Vec::with_capacity(specs.len());
    let mut built_streams: Vec<BuiltStream> = Vec::new();
    let mut form_fields_refs: Vec<Object> = Vec::new();
    let mut any_form_update = false;

    // Pre-register each source page's original ObjRef -> its first output ObjRef
    // so internal links & annotations pointing to retained pages stay valid.
    for (i, spec) in specs.iter().enumerate() {
        let out_num = 3 + i as u32;
        let page = spec.doc.pages.page(&spec.doc, spec.page)?;
        if let Some(id) = page.id {
            let sid = doc_id(&spec.doc);
            copier.page_map.entry((sid, id.num)).or_insert(out_num);
        }
    }

    // Materialize every output /Page dictionary and enqueue all referenced objects.
    for (i, spec) in specs.iter().enumerate() {
        let out_num = 3 + i as u32;
        let page = spec.doc.pages.page(&spec.doc, spec.page)?;
        let sid = doc_id(&spec.doc);
        let mut dict = (*page.dict).clone();

        // Remove tree/structure pointers that would drag in unrelated pages.
        dict.retain(|k| {
            let b = k.as_bytes();
            b != b"Parent" && b != b"StructParents" && b != b"B"
        });
        dict.insert("Type", Object::Name(Name::new(b"Page")));
        dict.insert("Parent", Object::Ref(ObjRef::new(2, 0)));

        // Materialize inherited geometry & resources.
        if !dict.contains("MediaBox") {
            dict.insert("MediaBox", rect_obj(page.media_box));
        }
        if !dict.contains("CropBox") && page.crop_box != page.media_box {
            dict.insert("CropBox", rect_obj(page.crop_box));
        }
        if !dict.contains("Resources") {
            if let Some(res) = &page.resources {
                dict.insert("Resources", Object::Dict(res.clone()));
            }
        }
        let rot = (page.rotate + spec.rotate_delta).rem_euclid(360);
        if rot != 0 {
            dict.insert("Rotate", Object::Int(rot as i64));
        } else {
            dict.retain(|k| k.as_bytes() != b"Rotate");
        }

        // Rewrite /Annots so each annotation's /P points to this new page,
        // apply any AcroForm updates, and append newly created annotations.
        let mut annot_objs = dict.get("Annots").map_or_else(Vec::new, |ann| {
            copier.remap_annots_vec(
                &spec.doc,
                sid,
                ann,
                ObjRef::new(out_num, 0),
                &spec.form_updates,
                &mut built_streams,
                &mut page_objs,
                &mut form_fields_refs,
            )
        });
        if !spec.form_updates.is_empty() {
            any_form_update = true;
        }
        let mut flat_ops = String::new();
        let mut flat_xobjs: Vec<(String, ObjRef)> = Vec::new();
        for (aidx, ann) in spec.annotations.iter().enumerate() {
            if let Annotation::Signature { rect, strokes, image_rgba, color, stroke_width, flatten: true } = ann {
                let (ops, xobj, mut streams) = build_flattened_signature(
                    *rect,
                    strokes,
                    image_rgba.as_ref(),
                    *color,
                    *stroke_width,
                    aidx,
                    &mut || copier.alloc(),
                );
                flat_ops.push_str(&ops);
                if let Some(x) = xobj {
                    flat_xobjs.push(x);
                }
                built_streams.append(&mut streams);
            } else if let Some((ann_obj, mut streams)) =
                build_annotation_object(ann, ObjRef::new(out_num, 0), &mut || copier.alloc())
            {
                let ann_num = copier.alloc();
                built_streams.append(&mut streams);
                // Store each newly added annotation as an indirect object so viewers can reference it cleanly
                page_objs.push((ann_num, ann_obj));
                annot_objs.push(Object::Ref(ObjRef::new(ann_num, 0)));
            }
        }
        let remapped_annots = (!annot_objs.is_empty()).then(|| Object::Array(Arc::new(annot_objs)));

        let mut new_dict = Dict::new();
        for (k, v) in dict.iter() {
            if k.as_bytes() == b"Parent" {
                new_dict.push(k.clone(), v.clone());
            } else if k.as_bytes() == b"Annots" {
                // Handled uniformly below so pages without prior /Annots also get new annotations.
                continue;
            } else {
                let mapped = copier.remap_obj(&spec.doc, sid, v, 0);
                new_dict.push(k.clone(), mapped);
            }
        }
        if let Some(ann) = remapped_annots {
            new_dict.insert("Annots", ann);
        }

        // Optional Watermark & Header/Footer vector overlays for this page
        let mut need_wm_gs = false;
        let mut need_wm_font = false;
        let mut need_hf_font = false;
        if let Some(wm) = &opts.watermark {
            if let Some(ops) = build_watermark_ops(wm, page.crop_box, i) {
                flat_ops.push_str(&ops);
                need_wm_gs = true;
                need_wm_font = true;
            }
        }
        if let Some(hf) = &opts.header_footer {
            if let Some(ops) = build_header_footer_ops(hf, page.crop_box, i, specs.len()) {
                flat_ops.push_str(&ops);
                need_hf_font = true;
            }
        }

        // If any signatures, watermarks, or headers/footers were stamped onto this page,
        // wrap existing contents in q ... Q and append a trailing content stream + resources.
        if !flat_ops.is_empty() {
            let wrap_q_num = copier.alloc();
            let wrap_q_bytes = b"q\n".to_vec();
            let mut qd = Dict::new();
            qd.insert("Length", Object::Int(wrap_q_bytes.len() as i64));
            built_streams.push(BuiltStream { num: wrap_q_num, dict: qd, data: wrap_q_bytes });

            let sig_num = copier.alloc();
            let mut sig_body = String::from("\nQ\n");
            sig_body.push_str(&flat_ops);
            let sig_bytes = sig_body.into_bytes();
            let mut sd = Dict::new();
            sd.insert("Length", Object::Int(sig_bytes.len() as i64));
            built_streams.push(BuiltStream { num: sig_num, dict: sd, data: sig_bytes });

            let mut new_contents = vec![Object::Ref(ObjRef::new(wrap_q_num, 0))];
            if let Some(existing_c) = new_dict.get("Contents").cloned() {
                match existing_c {
                    Object::Array(arr) => new_contents.extend(arr.iter().cloned()),
                    other => new_contents.push(other),
                }
            }
            new_contents.push(Object::Ref(ObjRef::new(sig_num, 0)));
            new_dict.insert("Contents", Object::Array(Arc::new(new_contents)));

            if !flat_xobjs.is_empty() || need_wm_gs || need_wm_font || need_hf_font {
                let mut res_dict = match new_dict.get("Resources").cloned() {
                    Some(Object::Dict(d)) => (*d).clone(),
                    Some(Object::Ref(r)) => {
                        // Look up the original page's resources directly so we don't mutate shared ones
                        page.resources
                            .as_ref()
                            .map(|d| {
                                let mut nd = Dict::new();
                                for (k, v) in d.iter() {
                                    nd.push(k.clone(), copier.remap_obj(&spec.doc, sid, v, 0));
                                }
                                nd
                            })
                            .unwrap_or_default()
                            .also_drop(r)
                    }
                    _ => Dict::new(),
                };
                if !flat_xobjs.is_empty() {
                    let mut xobj_dict = match res_dict.get("XObject").cloned() {
                        Some(Object::Dict(d)) => (*d).clone(),
                        _ => page
                            .resources
                            .as_ref()
                            .and_then(|res| res.get("XObject"))
                            .map(|o| spec.doc.resolve(o))
                            .and_then(|o| o.as_dict().cloned())
                            .map(|d| {
                                let mut nd = Dict::new();
                                for (k, v) in d.iter() {
                                    nd.push(k.clone(), copier.remap_obj(&spec.doc, sid, v, 0));
                                }
                                nd
                            })
                            .unwrap_or_default(),
                    };
                    for (xname, xref) in flat_xobjs {
                        xobj_dict.insert(xname.as_str(), Object::Ref(xref));
                    }
                    res_dict.insert("XObject", Object::Dict(Arc::new(xobj_dict)));
                }
                if need_wm_font || need_hf_font {
                    let mut font_dict = match res_dict.get("Font").cloned() {
                        Some(Object::Dict(d)) => (*d).clone(),
                        _ => page
                            .resources
                            .as_ref()
                            .and_then(|res| res.get("Font"))
                            .map(|o| spec.doc.resolve(o))
                            .and_then(|o| o.as_dict().cloned())
                            .map(|d| {
                                let mut nd = Dict::new();
                                for (k, v) in d.iter() {
                                    nd.push(k.clone(), copier.remap_obj(&spec.doc, sid, v, 0));
                                }
                                nd
                            })
                            .unwrap_or_default(),
                    };
                    let mk_base14 = |base: &[u8]| {
                        let mut fd = Dict::new();
                        fd.insert("Type", Object::Name(Name::new(b"Font")));
                        fd.insert("Subtype", Object::Name(Name::new(b"Type1")));
                        fd.insert("BaseFont", Object::Name(Name::new(base)));
                        fd.insert("Encoding", Object::Name(Name::new(b"WinAnsiEncoding")));
                        Object::Dict(Arc::new(fd))
                    };
                    if need_wm_font {
                        font_dict.insert("F_CRP_WM", mk_base14(b"Helvetica-Bold"));
                    }
                    if need_hf_font {
                        font_dict.insert("F_CRP_HF", mk_base14(b"Helvetica"));
                    }
                    res_dict.insert("Font", Object::Dict(Arc::new(font_dict)));
                }
                if need_wm_gs {
                    let mut gs_dict = match res_dict.get("ExtGState").cloned() {
                        Some(Object::Dict(d)) => (*d).clone(),
                        _ => page
                            .resources
                            .as_ref()
                            .and_then(|res| res.get("ExtGState"))
                            .map(|o| spec.doc.resolve(o))
                            .and_then(|o| o.as_dict().cloned())
                            .map(|d| {
                                let mut nd = Dict::new();
                                for (k, v) in d.iter() {
                                    nd.push(k.clone(), copier.remap_obj(&spec.doc, sid, v, 0));
                                }
                                nd
                            })
                            .unwrap_or_default(),
                    };
                    let op = opts.watermark.as_ref().map_or(0.18, |w| w.opacity.clamp(0.03, 1.0));
                    let mut gs = Dict::new();
                    gs.insert("Type", Object::Name(Name::new(b"ExtGState")));
                    gs.insert("ca", Object::Real(op));
                    gs.insert("CA", Object::Real(op));
                    gs_dict.insert("GS_CRP_WM", Object::Dict(Arc::new(gs)));
                    res_dict.insert("ExtGState", Object::Dict(Arc::new(gs_dict)));
                }
                new_dict.insert("Resources", Object::Dict(Arc::new(res_dict)));
            }
        }
        page_objs.push((out_num, Object::Dict(Arc::new(new_dict))));
    }

    // Preserve Optional Content Groups (/OCProperties) from source documents
    // so merged or extracted layered maps retain interactive PDF layers.
    let oc_props = collect_oc_properties(specs, &mut copier);

    // Drain the transitive closure of all referenced indirect objects (with optional optimization).
    let mut extra_objs: Vec<(u32, Object, Option<Vec<u8>>)> = Vec::new();
    while let Some((src_doc, sid, old_num, new_num)) = copier.queue.pop_front() {
        let obj = src_doc.get(ObjRef::new(old_num, 0));
        match obj {
            Object::Stream(ref stm) => {
                // 1) Optional oversized raster image downsampling
                let mut replaced = false;
                if let Some(dpi) = opts.downsample_dpi {
                    if stm.dict.name("Subtype") == Some(b"Image") {
                        if let Some((nd, nb)) = try_downsample_image(&src_doc, stm, dpi) {
                            extra_objs.push((new_num, Object::Dict(Arc::new(nd)), Some(nb)));
                            stats.images_downsampled += 1;
                            replaced = true;
                        }
                    }
                }
                if replaced {
                    continue;
                }

                let mut raw = src_doc.stream_raw(stm).into_owned();
                let mut d = clean_stream_dict(&src_doc, stm, raw.len());

                // 2) Lossless JPEG EXIF / XMP / IPTC / COM stripping
                if (opts.strip_exif || opts.strip_metadata)
                    && stm.dict.name("Subtype") == Some(b"Image")
                    && is_dct_stream(&src_doc, &stm.dict)
                {
                    if let Some(stripped) = strip_jpeg_metadata(&raw) {
                        raw = stripped;
                        d.insert("Length", Object::Int(raw.len() as i64));
                        stats.exif_stripped += 1;
                    }
                }

                // 3) Maximum Flate stream recompression (skip JPEG/JPX/JBIG2/CCITT image streams)
                if opts.recompress_streams && should_recompress_stream(&src_doc, &stm.dict) {
                    if let Ok(decoded) = src_doc.decode_stream(stm) {
                        if let Ok(recomp) = flate_best(&decoded) {
                            if recomp.len() + 4 < raw.len() {
                                raw = recomp;
                                d.retain(|k| {
                                    let kb = k.as_bytes();
                                    kb != b"Filter" && kb != b"DecodeParms" && kb != b"DP"
                                });
                                d.insert("Filter", Object::Name(Name::new(b"FlateDecode")));
                                d.insert("Length", Object::Int(raw.len() as i64));
                                stats.streams_recompressed += 1;
                            }
                        }
                    }
                }

                let mut remapped = Dict::new();
                for (k, v) in d.iter() {
                    if k.as_bytes() == b"Length" {
                        remapped.push(k.clone(), v.clone());
                    } else if opts.strip_metadata && k.as_bytes() == b"Metadata" {
                        continue;
                    } else {
                        remapped.push(k.clone(), copier.remap_obj(&src_doc, sid, v, 0));
                    }
                }
                d = remapped;
                extra_objs.push((new_num, Object::Dict(Arc::new(d)), Some(raw)));
            }
            other => {
                let mapped = copier.remap_obj(&src_doc, sid, &other, 0);
                extra_objs.push((new_num, mapped, None));
            }
        }
    }

    // Optional content-hash object deduplication (merges identical fonts/images/XObjects/streams).
    if opts.dedup_objects && extra_objs.len() > 1 {
        let mut by_hash: HashMap<u64, u32> = HashMap::default();
        let mut aliases: HashMap<u32, u32> = HashMap::default();
        let mut kept = Vec::with_capacity(extra_objs.len());
        for (num, obj, stream_bytes) in extra_objs {
            let h = hash_indirect_obj(&obj, stream_bytes.as_deref());
            if let Some(&canon) = by_hash.get(&h) {
                aliases.insert(num, canon);
                stats.objects_deduped += 1;
            } else {
                by_hash.insert(h, num);
                kept.push((num, obj, stream_bytes));
            }
        }
        if !aliases.is_empty() {
            for (_, obj) in &mut page_objs {
                *obj = rewrite_refs(obj, &aliases);
            }
            for bs in &mut built_streams {
                if let Object::Dict(d) = rewrite_refs(&Object::Dict(Arc::new(bs.dict.clone())), &aliases) {
                    bs.dict = (*d).clone();
                }
            }
            for (_, obj, _) in &mut kept {
                *obj = rewrite_refs(obj, &aliases);
            }
        }
        extra_objs = kept;
    }

    // Build /Catalog (1 0 R) and /Pages (2 0 R).
    let mut catalog = Dict::new();
    catalog.insert("Type", Object::Name(Name::new(b"Catalog")));
    catalog.insert("Pages", Object::Ref(ObjRef::new(2, 0)));
    if let Some(oc) = oc_props {
        catalog.insert("OCProperties", oc);
    }
    if !form_fields_refs.is_empty() {
        let mut acro = Dict::new();
        acro.insert("Fields", Object::Array(Arc::new(form_fields_refs)));
        if any_form_update {
            acro.insert("NeedAppearances", Object::Bool(true));
        }
        // Provide standard /Helv font in /DR so all PDF viewers can edit saved text fields too.
        let mut helv = Dict::new();
        helv.insert("Type", Object::Name(Name::new(b"Font")));
        helv.insert("Subtype", Object::Name(Name::new(b"Type1")));
        helv.insert("BaseFont", Object::Name(Name::new(b"Helvetica")));
        helv.insert("Encoding", Object::Name(Name::new(b"WinAnsiEncoding")));
        let mut fonts = Dict::new();
        fonts.insert("Helv", Object::Dict(Arc::new(helv)));
        let mut dr = Dict::new();
        dr.insert("Font", Object::Dict(Arc::new(fonts)));
        acro.insert("DR", Object::Dict(Arc::new(dr)));
        acro.insert("DA", Object::String(Name::new(b"/Helv 11 Tf 0 g")));
        catalog.insert("AcroForm", Object::Dict(Arc::new(acro)));
    }

    let kids: Vec<Object> = (0..specs.len())
        .map(|i| Object::Ref(ObjRef::new(3 + i as u32, 0)))
        .collect();
    let mut pages_dict = Dict::new();
    pages_dict.insert("Type", Object::Name(Name::new(b"Pages")));
    pages_dict.insert("Kids", Object::Array(Arc::new(kids)));
    pages_dict.insert("Count", Object::Int(specs.len() as i64));

    // Optional AES-256 (R6) encryption object
    let encryptor = opts.encrypt.as_ref().map(Encryptor::new_aes256_r6);
    let encrypt_num = encryptor.as_ref().map(|_| copier.alloc());

    let total_objs = copier.next_num as usize;
    let mut offsets: Vec<usize> = vec![0; total_objs];

    // Header (PDF 1.7 + binary comment per ISO 32000-1 §7.5.2)
    out.clear();
    out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

    let emit_obj = |out: &mut Vec<u8>, offsets: &mut [usize], num: u32, obj: &Object, stream: Option<&[u8]>| {
        if let Some(enc) = &encryptor {
            let mut enc_obj = enc.encrypt_object(obj);
            if let Some(raw) = stream {
                let ct = enc.encrypt_bytes(raw);
                if let Object::Dict(d) = &mut enc_obj {
                    let mut nd = (**d).clone();
                    nd.insert("Length", Object::Int(ct.len() as i64));
                    *d = Arc::new(nd);
                }
                write_indirect(out, offsets, num, &enc_obj, Some(&ct));
            } else {
                write_indirect(out, offsets, num, &enc_obj, None);
            }
        } else {
            write_indirect(out, offsets, num, obj, stream);
        }
    };

    emit_obj(out, &mut offsets, 1, &Object::Dict(Arc::new(catalog)), None);
    emit_obj(out, &mut offsets, 2, &Object::Dict(Arc::new(pages_dict)), None);
    for (num, obj) in &page_objs {
        emit_obj(out, &mut offsets, *num, obj, None);
    }
    for bs in &built_streams {
        emit_obj(out, &mut offsets, bs.num, &Object::Dict(Arc::new(bs.dict.clone())), Some(&bs.data));
    }
    for (num, obj, stream_bytes) in &extra_objs {
        emit_obj(out, &mut offsets, *num, obj, stream_bytes.as_deref());
    }
    // /Encrypt dictionary itself MUST NOT be encrypted!
    if let (Some(enc), Some(enum_id)) = (&encryptor, encrypt_num) {
        write_indirect(out, &mut offsets, enum_id, &Object::Dict(Arc::new(enc.encrypt_dict())), None);
    }

    // Cross-reference table & trailer
    let xref_offset = out.len();
    let mut hdr = String::new();
    let _ = writeln!(hdr, "xref\n0 {total_objs}");
    let _ = writeln!(hdr, "0000000000 65535 f ");
    out.extend_from_slice(hdr.as_bytes());
    let mut line = String::with_capacity(24);
    for &off in offsets.iter().skip(1) {
        line.clear();
        if off == 0 {
            let _ = writeln!(line, "0000000000 65535 f ");
        } else {
            let _ = writeln!(line, "{off:010} 00000 n ");
        }
        out.extend_from_slice(line.as_bytes());
    }
    let mut tr = String::new();
    let _ = writeln!(tr, "trailer");
    if let (Some(enc), Some(enum_id)) = (&encryptor, encrypt_num) {
        let mut hex = String::with_capacity(32);
        for b in enc.file_id {
            let _ = write!(hex, "{b:02X}");
        }
        let _ = writeln!(tr, "<< /Size {total_objs} /Root 1 0 R /Encrypt {enum_id} 0 R /ID [<{hex}> <{hex}>] >>");
    } else {
        let _ = writeln!(tr, "<< /Size {total_objs} /Root 1 0 R >>");
    }
    let _ = writeln!(tr, "startxref");
    let _ = writeln!(tr, "{xref_offset}");
    let _ = writeln!(tr, "%%EOF");
    out.extend_from_slice(tr.as_bytes());
    stats.output_bytes = out.len();
    Ok(stats)
}

/// Convenience helper: assemble `specs` and return the PDF bytes.
pub fn build_pdf(specs: &[PageSpec]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_pages(specs, &mut out)?;
    Ok(out)
}

/// Convenience helper: assemble `specs` with `WriteOptions` and return `(pdf_bytes, stats)`.
pub fn build_pdf_with_options(specs: &[PageSpec], opts: &WriteOptions) -> Result<(Vec<u8>, OptimizeStats)> {
    let mut out = Vec::new();
    let stats = write_pages_with_options(specs, opts, &mut out)?;
    Ok((out, stats))
}

/// Parse a 1-based page range specification like `"1-3, 7, 10-12"`, `"5-1"`,
/// `"3-"`, `"-4"`, `"odd"`, `"even"`, or `"all"` into 0-based page indices.
pub fn parse_page_ranges(spec: &str, total: usize) -> Result<Vec<usize>> {
    if total == 0 {
        return Err(Error::Syntax("document has no pages"));
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(Error::Syntax("page range is empty"));
    }
    let mut out = Vec::new();
    for raw_part in trimmed.split([',', ';']) {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "all" | "*" => {
                out.extend(0..total);
                continue;
            }
            "odd" => {
                out.extend((0..total).step_by(2));
                continue;
            }
            "even" => {
                out.extend((1..total).step_by(2));
                continue;
            }
            _ => {}
        }
        if let Some((a, b)) = part.split_once('-') {
            let start = if a.trim().is_empty() {
                1usize
            } else {
                a.trim().parse::<usize>().map_err(|_| Error::Syntax("invalid page number"))?
            };
            let end = if b.trim().is_empty() {
                total
            } else {
                b.trim().parse::<usize>().map_err(|_| Error::Syntax("invalid page number"))?
            };
            if start == 0 || end == 0 || start > total || end > total {
                return Err(Error::Syntax("page number out of bounds"));
            }
            if start <= end {
                for p in start..=end {
                    out.push(p - 1);
                }
            } else {
                for p in (end..=start).rev() {
                    out.push(p - 1);
                }
            }
        } else {
            let p = part.parse::<usize>().map_err(|_| Error::Syntax("invalid page number"))?;
            if p == 0 || p > total {
                return Err(Error::Syntax("page number out of bounds"));
            }
            out.push(p - 1);
        }
    }
    if out.is_empty() {
        return Err(Error::Syntax("page range matched no pages"));
    }
    Ok(out)
}

/// Format a list of 0-based page indices into a concise 1-based range string
/// (e.g., `[0, 1, 2, 6, 9, 10]` -> `"1-3, 7, 10-11"`).
pub fn format_page_ranges(pages: &[usize]) -> String {
    if pages.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i];
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] == end + 1 {
            i += 1;
            end = pages[i];
        }
        if start == end {
            parts.push(format!("{}", start + 1));
        } else {
            parts.push(format!("{}-{}", start + 1, end + 1));
        }
        i += 1;
    }
    parts.join(", ")
}

/// Split a document into `(sanitized_title, 0-based page indices)` chunks using
/// top-level outline (bookmark) entries.
pub fn split_by_outline(doc: &Arc<Document>) -> Vec<(String, Vec<usize>)> {
    let total = doc.pages.count();
    if total == 0 {
        return Vec::new();
    }
    let items = nav::outline(doc);
    let mut chapters: Vec<(usize, String)> = Vec::new();
    for item in items.iter().filter(|i| i.level == 0) {
        if let Some(Target::Page { index, .. }) = item.target(doc) {
            if index < total {
                chapters.push((index, item.title.clone()));
            }
        }
    }
    if chapters.is_empty() {
        return Vec::new();
    }
    chapters.sort_by_key(|(idx, _)| *idx);
    // Keep the first title for any duplicate start page.
    let mut dedup: Vec<(usize, String)> = Vec::new();
    for (idx, title) in chapters {
        if dedup.last().is_none_or(|(prev, _)| *prev != idx) {
            dedup.push((idx, title));
        }
    }
    let mut out = Vec::new();
    if dedup[0].0 > 0 {
        out.push(("front_matter".into(), (0..dedup[0].0).collect()));
    }
    for w in 0..dedup.len() {
        let start = dedup[w].0;
        let end = dedup.get(w + 1).map_or(total, |n| n.0);
        if start < end {
            let slug = sanitize_filename(&dedup[w].1, w + 1);
            out.push((slug, (start..end).collect()));
        }
    }
    out
}

fn sanitize_filename(title: &str, fallback_num: usize) -> String {
    let mut s = String::new();
    let mut last_us = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
            last_us = false;
        } else if !last_us && !s.is_empty() {
            s.push('_');
            last_us = true;
        }
        if s.len() >= 48 {
            break;
        }
    }
    let s = s.trim_matches('_');
    if s.is_empty() {
        format!("chapter_{fallback_num:02}")
    } else {
        s.to_string()
    }
}

// --------------------------------------------------------------- object copier

#[inline]
fn doc_id(doc: &Arc<Document>) -> usize {
    Arc::as_ptr(doc) as usize
}

fn rect_obj(r: Rect) -> Object {
    Object::Array(Arc::new(vec![
        Object::Real(r.x0),
        Object::Real(r.y0),
        Object::Real(r.x1),
        Object::Real(r.y1),
    ]))
}

struct Copier {
    next_num: u32,
    /// `(src_doc_ptr, old_obj_num) -> new_obj_num` for copied indirect objects.
    map: HashMap<(usize, u32), u32>,
    /// `(src_doc_ptr, old_page_obj_num) -> new_page_obj_num` for retained pages.
    page_map: HashMap<(usize, u32), u32>,
    queue: VecDeque<(Arc<Document>, usize, u32, u32)>,
}

impl Copier {
    fn new(next_num: u32) -> Self {
        Copier {
            next_num,
            map: HashMap::default(),
            page_map: HashMap::default(),
            queue: VecDeque::new(),
        }
    }

    fn alloc(&mut self) -> u32 {
        let n = self.next_num;
        self.next_num += 1;
        n
    }

    fn copy_ref(&mut self, doc: &Arc<Document>, sid: usize, old: ObjRef) -> Object {
        if let Some(&new_page) = self.page_map.get(&(sid, old.num)) {
            return Object::Ref(ObjRef::new(new_page, 0));
        }
        if let Some(&new_num) = self.map.get(&(sid, old.num)) {
            return Object::Ref(ObjRef::new(new_num, 0));
        }
        // Peek target to avoid pulling in dropped /Page, /Pages, /Catalog, or /StructTreeRoot trees.
        let target = doc.get(old);
        if let Object::Dict(ref d) = target {
            if let Some(t) = d.name("Type") {
                if matches!(t, b"Page" | b"Pages" | b"Catalog" | b"StructTreeRoot" | b"StructElem") {
                    return Object::Null;
                }
            }
        }
        if matches!(target, Object::Null) {
            return Object::Null;
        }
        let new_num = self.alloc();
        self.map.insert((sid, old.num), new_num);
        self.queue.push_back((doc.clone(), sid, old.num, new_num));
        Object::Ref(ObjRef::new(new_num, 0))
    }

    fn remap_obj(&mut self, doc: &Arc<Document>, sid: usize, obj: &Object, depth: u32) -> Object {
        if depth > 64 {
            return Object::Null;
        }
        match obj {
            Object::Ref(r) => self.copy_ref(doc, sid, *r),
            Object::Array(arr) => {
                let v: Vec<Object> = arr.iter().map(|o| self.remap_obj(doc, sid, o, depth + 1)).collect();
                Object::Array(Arc::new(v))
            }
            Object::Dict(d) => {
                let mut out = Dict::new();
                for (k, v) in d.iter() {
                    // Never follow /Parent or /StructTreeRoot links inside copied dicts.
                    let kb = k.as_bytes();
                    if kb == b"StructTreeRoot" {
                        continue;
                    }
                    out.push(k.clone(), self.remap_obj(doc, sid, v, depth + 1));
                }
                Object::Dict(Arc::new(out))
            }
            other => other.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn remap_annots_vec(
        &mut self,
        doc: &Arc<Document>,
        sid: usize,
        annots: &Object,
        page_ref: ObjRef,
        form_updates: &[FormUpdate],
        built_streams: &mut Vec<BuiltStream>,
        indirect_objs: &mut Vec<(u32, Object)>,
        form_fields_refs: &mut Vec<Object>,
    ) -> Vec<Object> {
        let resolved = doc.resolve(annots);
        let Some(arr) = resolved.as_array() else {
            return Vec::new();
        };
        let mut out_arr = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let a = doc.resolve(item);
            let Some(d) = a.as_dict() else { continue };
            let is_widget = d.name("Subtype") == Some(b"Widget");
            let update = form_updates.iter().rev().find(|u| u.annot_index == idx);
            let mut nd = Dict::new();
            for (k, v) in d.iter() {
                let kb = k.as_bytes();
                if kb == b"P" {
                    nd.push(k.clone(), Object::Ref(page_ref));
                } else if kb == b"Popup" {
                    continue;
                } else if is_widget && update.is_some() && matches!(kb, b"V" | b"AS" | b"AP" | b"Parent") {
                    // Replace with updated value & freshly generated appearance stream below.
                    continue;
                } else {
                    nd.push(k.clone(), self.remap_obj(doc, sid, v, 0));
                }
            }
            if is_widget {
                if let Some(upd) = update {
                    // Materialize inherited field attributes (/FT, /T, /Ff, /Opt, /MaxLen, /DA)
                    // when detaching from a shared /Parent so the saved widget stays self-contained.
                    let mut cur = d.clone();
                    for _ in 0..8 {
                        let Some(par) = cur.get("Parent").map(|o| doc.resolve(o)) else { break };
                        let Some(pd) = par.as_dict() else { break };
                        for key in ["FT", "T", "Ff", "Opt", "MaxLen", "DA", "Q"] {
                            if !nd.contains(key) {
                                if let Some(val) = pd.get(key) {
                                    nd.insert(key, self.remap_obj(doc, sid, val, 0));
                                }
                            }
                        }
                        cur = pd.clone();
                    }
                    let rect = d
                        .get("Rect")
                        .map(|o| doc.resolve_deep(o))
                        .and_then(|o| o.f64_array())
                        .and_then(|v| Rect::from_slice(&v))
                        .unwrap_or(Rect::new(0.0, 0.0, 100.0, 20.0));
                    let mut streams = apply_form_update(&mut nd, rect, &upd.value, &mut || self.alloc());
                    built_streams.append(&mut streams);
                }
                let w_num = self.alloc();
                // Emit widget as an indirect Dict object so Catalog /AcroForm /Fields can reference it!
                indirect_objs.push((w_num, Object::Dict(Arc::new(nd))));
                let wref = Object::Ref(ObjRef::new(w_num, 0));
                form_fields_refs.push(wref.clone());
                out_arr.push(wref);
            } else {
                out_arr.push(Object::Dict(Arc::new(nd)));
            }
        }
        out_arr
    }
}

trait AlsoDrop: Sized {
    fn also_drop<T>(self, _: T) -> Self {
        self
    }
}
impl<S> AlsoDrop for S {}

fn collect_oc_properties(specs: &[PageSpec], copier: &mut Copier) -> Option<Object> {
    let mut seen_docs = Vec::new();
    let mut all_ocgs: Vec<Object> = Vec::new();
    let mut all_order: Vec<Object> = Vec::new();
    let mut all_off: Vec<Object> = Vec::new();
    let mut all_on: Vec<Object> = Vec::new();
    let mut all_locked: Vec<Object> = Vec::new();

    for spec in specs {
        let sid = doc_id(&spec.doc);
        if seen_docs.contains(&sid) {
            continue;
        }
        seen_docs.push(sid);
        let Some(cat) = spec.doc.catalog() else { continue };
        let Some(ocp) = cat.get("OCProperties").map(|o| spec.doc.resolve(o)) else { continue };
        let Some(ocp_d) = ocp.as_dict() else { continue };
        if let Some(ocgs) = ocp_d.get("OCGs").map(|o| spec.doc.resolve(o)) {
            if let Some(arr) = ocgs.as_array() {
                for g in arr {
                    let mapped = copier.remap_obj(&spec.doc, sid, g, 0);
                    if !matches!(mapped, Object::Null) {
                        all_ocgs.push(mapped);
                    }
                }
            }
        }
        if let Some(d_obj) = ocp_d.get("D").map(|o| spec.doc.resolve(o)) {
            if let Some(d_dict) = d_obj.as_dict() {
                if let Some(ord) = d_dict.get("Order").map(|o| spec.doc.resolve(o)) {
                    if let Some(arr) = ord.as_array() {
                        for item in arr {
                            all_order.push(copier.remap_obj(&spec.doc, sid, item, 0));
                        }
                    }
                }
                for (key, dst) in [("OFF", &mut all_off), ("ON", &mut all_on), ("Locked", &mut all_locked)] {
                    if let Some(list) = d_dict.get(key).map(|o| spec.doc.resolve(o)) {
                        if let Some(arr) = list.as_array() {
                            for item in arr {
                                let mapped = copier.remap_obj(&spec.doc, sid, item, 0);
                                if !matches!(mapped, Object::Null) {
                                    dst.push(mapped);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if all_ocgs.is_empty() {
        return None;
    }
    let mut d_dict = Dict::new();
    d_dict.insert("BaseState", Object::Name(Name::new(b"ON")));
    if !all_order.is_empty() {
        d_dict.insert("Order", Object::Array(Arc::new(all_order)));
    }
    if !all_off.is_empty() {
        d_dict.insert("OFF", Object::Array(Arc::new(all_off)));
    }
    if !all_on.is_empty() {
        d_dict.insert("ON", Object::Array(Arc::new(all_on)));
    }
    if !all_locked.is_empty() {
        d_dict.insert("Locked", Object::Array(Arc::new(all_locked)));
    }
    let mut ocp = Dict::new();
    ocp.insert("OCGs", Object::Array(Arc::new(all_ocgs)));
    ocp.insert("D", Object::Dict(Arc::new(d_dict)));
    Some(Object::Dict(Arc::new(ocp)))
}

fn clean_stream_dict(doc: &Document, stm: &Stream, raw_len: usize) -> Dict {
    let mut d = stm.dict.clone();
    d.insert("Length", Object::Int(raw_len as i64));
    // Strip /Crypt filter if present because `stream_raw()` already decrypted it.
    if let Some(f) = d.get("Filter") {
        let resolved = doc.resolve(f);
        if resolved.as_name() == Some(b"Crypt") {
            d.retain(|k| k.as_bytes() != b"Filter" && k.as_bytes() != b"DecodeParms");
        }
    }
    d
}

// --------------------------------------------------------------- PDF serializer

fn write_indirect(out: &mut Vec<u8>, offsets: &mut [usize], num: u32, obj: &Object, stream: Option<&[u8]>) {
    offsets[num as usize] = out.len();
    let _ = write!(out_str(out), "{num} 0 obj\n");
    write_obj(out, obj);
    if let Some(data) = stream {
        out.extend_from_slice(b"\nstream\n");
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream");
    }
    out.extend_from_slice(b"\nendobj\n");
}

struct VecWriter<'a>(&'a mut Vec<u8>);
impl std::fmt::Write for VecWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}
fn out_str(v: &mut Vec<u8>) -> VecWriter<'_> {
    VecWriter(v)
}

fn write_obj(out: &mut Vec<u8>, obj: &Object) {
    match obj {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Bool(true) => out.extend_from_slice(b"true"),
        Object::Bool(false) => out.extend_from_slice(b"false"),
        Object::Int(i) => {
            let _ = write!(out_str(out), "{i}");
        }
        Object::Real(r) => {
            if !r.is_finite() {
                out.push(b'0');
            } else if r.fract() == 0.0 && r.abs() < 1e15 {
                let _ = write!(out_str(out), "{}", *r as i64);
            } else {
                // PDF forbids scientific notation; format cleanly and trim trailing zeros.
                let mut s = format!("{r:.6}");
                if s.contains('.') {
                    while s.ends_with('0') {
                        s.pop();
                    }
                    if s.ends_with('.') {
                        s.pop();
                    }
                }
                if s == "-0" {
                    out.push(b'0');
                } else {
                    out.extend_from_slice(s.as_bytes());
                }
            }
        }
        Object::Name(n) => write_name(out, n.as_bytes()),
        Object::String(s) => write_string(out, s.as_bytes()),
        Object::Array(a) => {
            out.push(b'[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_obj(out, item);
            }
            out.push(b']');
        }
        Object::Dict(d) => {
            out.extend_from_slice(b"<<");
            for (k, v) in d.iter() {
                out.push(b' ');
                write_name(out, k.as_bytes());
                out.push(b' ');
                write_obj(out, v);
            }
            out.extend_from_slice(b" >>");
        }
        Object::Ref(r) => {
            let _ = write!(out_str(out), "{} {} R", r.num, r.gen);
        }
        Object::Stream(_) => out.extend_from_slice(b"null"),
    }
}

fn write_name(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'/');
    for &b in bytes {
        let special = b < 0x21
            || b > 0x7e
            || matches!(b, b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
        if special {
            let _ = write!(out_str(out), "#{b:02X}");
        } else {
            out.push(b);
        }
    }
}

fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    let ascii = bytes.iter().all(|&b| (0x20..=0x7e).contains(&b) || b == b'\n' || b == b'\r' || b == b'\t');
    if ascii {
        out.push(b'(');
        for &b in bytes {
            match b {
                b'(' | b')' | b'\\' => {
                    out.push(b'\\');
                    out.push(b);
                }
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\t' => out.extend_from_slice(b"\\t"),
                _ => out.push(b),
            }
        }
        out.push(b')');
    } else {
        out.push(b'<');
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize]);
            out.push(HEX[(b & 0xf) as usize]);
        }
        out.push(b'>');
    }
}

fn flate_best(data: &[u8]) -> std::io::Result<Vec<u8>> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data)?;
    enc.finish()
}

fn should_recompress_stream(doc: &Document, dict: &Dict) -> bool {
    if dict.name("Subtype") == Some(b"Image") {
        // Leave JPEG/JPX/JBIG2/CCITT image encodings intact unless explicitly downsampled.
        if let Some(f) = dict.get("Filter").map(|o| doc.resolve(o)) {
            let is_img_codec = |o: &Object| {
                matches!(
                    o.as_name(),
                    Some(b"DCTDecode" | b"DCT" | b"JPXDecode" | b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF")
                )
            };
            match &f {
                Object::Array(a) if a.iter().any(|x| is_img_codec(&doc.resolve(x))) => return false,
                other if is_img_codec(other) => return false,
                _ => {}
            }
        }
    }
    true
}

/// Box-filter downsample oversized 8-bit DeviceRGB / DeviceGray raster Image XObjects when their
/// long dimension exceeds the target pixel cap for `dpi` (e.g. 150 DPI -> 1650 px on an 11" page).
fn try_downsample_image(doc: &Document, stm: &Stream, dpi: u32) -> Option<(Dict, Vec<u8>)> {
    if stm.dict.contains("SMask") || stm.dict.contains("Mask") || stm.dict.contains("ImageMask") {
        return None;
    }
    let w = doc.resolve(stm.dict.get("Width")?).as_i64()? as usize;
    let h = doc.resolve(stm.dict.get("Height")?).as_i64()? as usize;
    let bpc = stm.dict.get("BitsPerComponent").map(|o| doc.resolve(o)).and_then(|o| o.as_i64()).unwrap_or(8);
    if bpc != 8 || w < 64 || h < 64 {
        return None;
    }
    let max_px = (dpi.clamp(72, 300) as usize) * 11; // ~1650 px at 150 DPI, ~1100 px at 100 DPI
    let long_side = w.max(h);
    if long_side <= max_px {
        return None;
    }
    let cs_name = doc.resolve(stm.dict.get("ColorSpace")?).as_name()?.to_vec();
    let comps: usize = match cs_name.as_slice() {
        b"DeviceRGB" | b"RGB" => 3,
        b"DeviceGray" | b"G" => 1,
        _ => return None,
    };
    let raw_orig_len = doc.stream_raw(stm).len();

    // Decode pixels (supports raw/Flate and DCTDecode JPEG)
    let pixels: Vec<u8> = if is_dct_stream(doc, &stm.dict) {
        let raw = doc.stream_raw(stm);
        let opts = zune_core::options::DecoderOptions::default()
            .jpeg_set_out_colorspace(if comps == 1 {
                zune_core::colorspace::ColorSpace::Luma
            } else {
                zune_core::colorspace::ColorSpace::RGB
            });
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(raw.as_ref()), opts);
        dec.decode().ok()?
    } else {
        doc.decode_stream(stm).ok()?
    };
    if pixels.len() < w * h * comps {
        return None;
    }

    let nw = ((w * max_px) / long_side).max(16);
    let nh = ((h * max_px) / long_side).max(16);
    let mut down = vec![0u8; nw * nh * comps];
    for ny in 0..nh {
        let y0 = ny * h / nh;
        let y1 = ((ny + 1) * h / nh).max(y0 + 1).min(h);
        for nx in 0..nw {
            let x0 = nx * w / nw;
            let x1 = ((nx + 1) * w / nw).max(x0 + 1).min(w);
            let cnt = ((y1 - y0) * (x1 - x0)) as u32;
            let mut acc = [0u32; 3];
            for sy in y0..y1 {
                let row = sy * w * comps;
                for sx in x0..x1 {
                    let off = row + sx * comps;
                    for c in 0..comps {
                        acc[c] += pixels[off + c] as u32;
                    }
                }
            }
            let dst = (ny * nw + nx) * comps;
            for c in 0..comps {
                down[dst + c] = ((acc[c] + cnt / 2) / cnt) as u8;
            }
        }
    }

    let comp = flate_best(&down).ok()?;
    if comp.len() + 64 >= raw_orig_len {
        return None;
    }

    let mut d = Dict::new();
    d.insert("Type", Object::Name(Name::new(b"XObject")));
    d.insert("Subtype", Object::Name(Name::new(b"Image")));
    d.insert("Width", Object::Int(nw as i64));
    d.insert("Height", Object::Int(nh as i64));
    d.insert("ColorSpace", Object::Name(Name::new(&cs_name)));
    d.insert("BitsPerComponent", Object::Int(8));
    d.insert("Filter", Object::Name(Name::new(b"FlateDecode")));
    d.insert("Length", Object::Int(comp.len() as i64));
    Some((d, comp))
}

fn hash_indirect_obj(obj: &Object, stream: Option<&[u8]>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut buf = Vec::with_capacity(256);
    write_obj(&mut buf, obj);
    buf.hash(&mut h);
    if let Some(s) = stream {
        1u8.hash(&mut h);
        s.hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    h.finish()
}

fn rewrite_refs(obj: &Object, aliases: &HashMap<u32, u32>) -> Object {
    match obj {
        Object::Ref(r) => {
            if let Some(&canon) = aliases.get(&r.num) {
                Object::Ref(ObjRef::new(canon, 0))
            } else {
                Object::Ref(*r)
            }
        }
        Object::Array(a) => Object::Array(Arc::new(a.iter().map(|v| rewrite_refs(v, aliases)).collect())),
        Object::Dict(d) => {
            let mut out = Dict::new();
            for (k, v) in d.iter() {
                out.push(k.clone(), rewrite_refs(v, aliases));
            }
            Object::Dict(Arc::new(out))
        }
        other => other.clone(),
    }
}

/// Build an in-memory 1-page PDF `Document` wrapping a raw 24-bit RGB image at `(w_pt, h_pt)`.
/// Used to export annotated/edited DjVu pages into standard PDF documents cleanly.
pub fn pdf_from_rgb_image(
    w_pt: f64,
    h_pt: f64,
    img_w: u32,
    img_h: u32,
    rgb: &[u8],
) -> Result<Arc<Document>> {
    pdf_from_rgb_image_with_overlay(w_pt, h_pt, img_w, img_h, rgb, "", &[])
}

/// Build an in-memory 1-page PDF `Document` wrapping a Flate-compressed RGB image plus optional
/// invisible searchable PDF text operators (`3 Tr`) and clickable URI `/Link` annotations.
pub fn pdf_from_rgb_image_with_overlay(
    w_pt: f64,
    h_pt: f64,
    img_w: u32,
    img_h: u32,
    rgb: &[u8],
    invisible_text_ops: &str,
    uri_links: &[(f64, f64, f64, f64, String)],
) -> Result<Arc<Document>> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(rgb)?;
    let comp = enc.finish()?;

    let mut content = format!("q {w_pt:.3} 0 0 {h_pt:.3} 0 0 cm /Im0 Do Q\n");
    if !invisible_text_ops.is_empty() {
        content.push_str("q 3 Tr\n");
        content.push_str(invisible_text_ops);
        content.push_str("Q\n");
    }

    let n_links = uri_links.len();
    let total_objs = 7 + n_links;
    let mut out = Vec::with_capacity(comp.len() + content.len() + 1024);
    out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    let mut offs = vec![0usize; total_objs];

    offs[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offs[2] = out.len();
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");

    let mut annots_str = String::new();
    if n_links > 0 {
        annots_str.push_str(" /Annots [");
        for i in 0..n_links {
            let _ = write!(annots_str, "{} 0 R ", 7 + i);
        }
        annots_str.push(']');
    }
    offs[3] = out.len();
    out.extend_from_slice(
        format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_pt:.3} {h_pt:.3}] /Resources << /XObject << /Im0 5 0 R >> /Font << /F1 6 0 R >> >> /Contents 4 0 R{annots_str} >>\nendobj\n"
        )
        .as_bytes(),
    );
    offs[4] = out.len();
    out.extend_from_slice(
        format!("4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n", content.len()).as_bytes(),
    );
    offs[5] = out.len();
    out.extend_from_slice(
        format!(
            "5 0 obj\n<< /Type /XObject /Subtype /Image /Width {img_w} /Height {img_h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            comp.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&comp);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    offs[6] = out.len();
    out.extend_from_slice(
        b"6 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    for (idx, (x0, y0, x1, y1, uri)) in uri_links.iter().enumerate() {
        let onum = 7 + idx;
        offs[onum] = out.len();
        let mut lit = Vec::with_capacity(uri.len() + 2);
        write_string(&mut lit, uri.as_bytes());
        out.extend_from_slice(
            format!(
                "{onum} 0 obj\n<< /Type /Annot /Subtype /Link /Border [0 0 0] /Rect [{x0:.2} {y0:.2} {x1:.2} {y1:.2}] /A << /S /URI /URI "
            )
            .as_bytes(),
        );
        out.extend_from_slice(&lit);
        out.extend_from_slice(b" >> >>\nendobj\n");
    }

    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {total_objs}\n0000000000 65535 f \n").as_bytes());
    for &o in &offs[1..] {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    Document::from_bytes(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pdf(pages: &[(f64, f64, &str)]) -> Arc<Document> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.7\n");
        let mut kids = String::new();
        let mut objs = String::new();
        let font_id = 3 + pages.len() * 2;
        for (i, (w, h, text)) in pages.iter().enumerate() {
            let pid = 3 + i * 2;
            let cid = pid + 1;
            kids.push_str(&format!("{pid} 0 R "));
            let stream = format!("BT /F1 18 Tf 40 40 Td ({text}) Tj ET");
            objs.push_str(&format!(
                "{pid} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {cid} 0 R >> endobj\n"
            ));
            objs.push_str(&format!(
                "{cid} 0 obj << /Length {} >>\nstream\n{stream}\nendstream\nendobj\n",
                stream.len()
            ));
        }
        objs.push_str(&format!("{font_id} 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n"));
        let body = format!(
            "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count {} /Kids [{kids}] >> endobj\n{objs}",
            pages.len()
        );
        buf.extend_from_slice(body.as_bytes());
        Document::from_bytes(buf).unwrap()
    }

    #[test]
    fn merge_reorder_duplicate_and_rotate_roundtrip() {
        let a = sample_pdf(&[(600.0, 800.0, "Alpha 1"), (600.0, 800.0, "Alpha 2")]);
        let b = sample_pdf(&[(500.0, 700.0, "Beta 1")]);
        let specs = vec![
            PageSpec::new(a.clone(), 1),
            PageSpec::rotated(b.clone(), 0, 90),
            PageSpec::new(a.clone(), 0),
            PageSpec::rotated(a.clone(), 0, 180),
        ];
        let bytes = build_pdf(&specs).unwrap();
        let out = Document::from_bytes(bytes).unwrap();
        assert_eq!(out.pages.count(), 4);

        let p0 = out.pages.page(&out, 0).unwrap();
        let p1 = out.pages.page(&out, 1).unwrap();
        let p2 = out.pages.page(&out, 2).unwrap();
        let p3 = out.pages.page(&out, 3).unwrap();
        assert_eq!(p0.size(), (600.0, 800.0));
        assert_eq!(p1.rotate, 90);
        assert_eq!(p1.size(), (700.0, 500.0));
        assert_eq!(p2.rotate, 0);
        assert_eq!(p3.rotate, 180);

        let r = crate::render::Renderer::new(out.clone());
        let cancel = crate::render::Cancel::default();
        assert!(r.text(&p0, &cancel).unwrap().text.contains("Alpha 2"));
        assert!(r.text(&p1, &cancel).unwrap().text.contains("Beta 1"));
        assert!(r.text(&p2, &cancel).unwrap().text.contains("Alpha 1"));
        assert!(r.text(&p3, &cancel).unwrap().text.contains("Alpha 1"));
    }

    #[test]
    fn parses_and_formats_page_ranges() {
        assert_eq!(parse_page_ranges("1-3, 7, 10-12", 12).unwrap(), vec![0, 1, 2, 6, 9, 10, 11]);
        assert_eq!(parse_page_ranges("3-1, 5-", 6).unwrap(), vec![2, 1, 0, 4, 5]);
        assert_eq!(parse_page_ranges("odd", 6).unwrap(), vec![0, 2, 4]);
        assert_eq!(parse_page_ranges("even", 6).unwrap(), vec![1, 3, 5]);
        assert_eq!(format_page_ranges(&[0, 1, 2, 6, 9, 10, 11]), "1-3, 7, 10-12");
        assert!(parse_page_ranges("0-2", 5).is_err());
        assert!(parse_page_ranges("6", 5).is_err());
    }

    #[test]
    fn annotations_forms_and_signatures_roundtrip_and_render() {
        use crate::annot::{existing_notes, form_fields, FormKind, FormValue};

        // Build a minimal PDF containing interactive AcroForm fields (Text, CheckBox, Radio, Choice)
        let pdf_src = b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 7 0 R 8 0 R] >> >> endobj
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >> endobj
4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj
5 0 obj << /Type /Annot /Subtype /Widget /FT /Tx /T (FullName) /Rect [50 700 260 724] /V (Alice) /DA (/F1 12 Tf 0 g) >> endobj
6 0 obj << /Type /Annot /Subtype /Widget /FT /Btn /T (Agree) /Rect [50 660 66 676] /V /Off /AS /Off >> endobj
7 0 obj << /Type /Annot /Subtype /Widget /FT /Btn /Ff 32768 /T (Plan) /Rect [50 620 66 636] /V /Off /AS /Off /AP << /N << /Pro 9 0 R /Off 9 0 R >> >> >> endobj
8 0 obj << /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (Country) /Rect [50 570 220 594] /Opt [(Spain) (France) (Japan)] /V (Spain) >> endobj
9 0 obj << /Type /XObject /Subtype /Form /BBox [0 0 16 16] /Length 0 >>\nstream\n\nendstream\nendobj
";
        let doc = Document::from_bytes(pdf_src.to_vec()).unwrap();
        let page0 = doc.pages.page(&doc, 0).unwrap();
        let fields = form_fields(&doc, &page0);
        assert_eq!(fields.len(), 4);
        assert!(matches!(&fields[0].kind, FormKind::Text { value, .. } if value == "Alice"));
        assert!(matches!(&fields[1].kind, FormKind::CheckBox { checked: false, .. }));
        assert!(matches!(&fields[2].kind, FormKind::Radio { state_name, selected: false, .. } if state_name == "Pro"));
        assert!(matches!(&fields[3].kind, FormKind::Choice { options, value, .. } if options.len() == 3 && value == "Spain"));

        let mut spec = PageSpec::new(doc.clone(), 0);
        spec.form_updates = vec![
            FormUpdate { annot_index: 0, value: FormValue::Text("Joan Corpeti".into()) },
            FormUpdate { annot_index: 1, value: FormValue::CheckBox { checked: true, on_state: "Yes".into() } },
            FormUpdate { annot_index: 2, value: FormValue::Radio { selected: true, state_name: "Pro".into() } },
            FormUpdate { annot_index: 3, value: FormValue::Choice("Japan".into()) },
        ];
        spec.annotations = vec![
            Annotation::Highlight {
                quads: vec![[50.0, 520.0, 240.0, 520.0, 50.0, 504.0, 240.0, 504.0]],
                color: [1.0, 0.85, 0.2],
                opacity: 0.45,
                note: "Important".into(),
            },
            Annotation::Underline {
                quads: vec![[50.0, 490.0, 200.0, 490.0, 50.0, 476.0, 200.0, 476.0]],
                color: [0.2, 0.6, 1.0],
                note: String::new(),
            },
            Annotation::StrikeOut {
                quads: vec![[50.0, 460.0, 180.0, 460.0, 50.0, 446.0, 180.0, 446.0]],
                color: [0.9, 0.25, 0.25],
                note: String::new(),
            },
            Annotation::StickyNote { x: 320.0, y: 500.0, color: [1.0, 0.82, 0.24], text: "Check figure 3".into() },
            Annotation::FreeText {
                rect: Rect::new(50.0, 380.0, 280.0, 420.0),
                text: "Reviewed and approved".into(),
                font_size: 13.0,
                color: [0.1, 0.1, 0.15],
                font: crate::annot::FreeTextFont::Serif,
                bg_color: Some([1.0, 0.98, 0.88]),
            },
            Annotation::Ink {
                strokes: vec![vec![(50.0, 320.0), (90.0, 340.0), (140.0, 310.0)]],
                color: [0.1, 0.3, 0.85],
                width: 2.2,
                opacity: 1.0,
            },
            Annotation::Arrow { from: (200.0, 320.0), to: (205.0, 322.0), color: [0.85, 0.2, 0.2], width: 2.0 },
            Annotation::Arrow { from: (200.0, 320.0), to: (320.0, 360.0), color: [0.85, 0.2, 0.2], width: 2.0 },
            Annotation::RectShape { rect: Rect::new(50.0, 220.0, 170.0, 280.0), color: [0.2, 0.7, 0.4], width: 2.0, fill: None },
            Annotation::CircleShape { rect: Rect::new(200.0, 220.0, 300.0, 280.0), color: [0.8, 0.5, 0.1], width: 2.0, fill: None },
            Annotation::Signature {
                rect: Rect::new(50.0, 110.0, 220.0, 170.0),
                strokes: vec![vec![(0.05, 0.8), (0.3, 0.2), (0.55, 0.7), (0.95, 0.3)]],
                image_rgba: None,
                color: [0.08, 0.12, 0.35],
                stroke_width: 2.0,
                flatten: true,
            },
        ];

        let out_bytes = build_pdf(&[spec]).unwrap();
        let reloaded = Document::from_bytes(out_bytes).unwrap();
        let rp = reloaded.pages.page(&reloaded, 0).unwrap();

        // Check updated AcroForm fields persisted cleanly
        let rfields = form_fields(&reloaded, &rp);
        assert_eq!(rfields.len(), 4);
        assert!(matches!(&rfields[0].kind, FormKind::Text { value, .. } if value == "Joan Corpeti"));
        assert!(matches!(&rfields[1].kind, FormKind::CheckBox { checked: true, .. }));
        assert!(matches!(&rfields[2].kind, FormKind::Radio { selected: true, .. }));
        assert!(matches!(&rfields[3].kind, FormKind::Choice { value, .. } if value == "Japan"));

        // Check sticky note + highlight note persisted
        let notes = existing_notes(&reloaded, &rp);
        assert!(notes.iter().any(|n| n.text == "Check figure 3"));
        assert!(notes.iter().any(|n| n.text == "Important"));

        // Render the reloaded page and verify pixels were actually painted (not all white)
        let renderer = crate::render::Renderer::new(reloaded.clone());
        let pix = renderer.render(&rp, 600, 800, &crate::render::Cancel::default()).unwrap();
        let non_white = pix.pixmap.data().chunks_exact(4).filter(|p| p[0] != 255 || p[1] != 255 || p[2] != 255).count();
        assert!(non_white > 1500, "expected annotations + filled forms + flattened signature to render visibly, got {non_white} pixels");
    }

    #[test]
    fn aes256_encrypt_unlock_optimize_and_stamp_roundtrip() {
        let doc = sample_pdf(&[(500.0, 700.0, "Hello Confidential"), (500.0, 700.0, "Second Page")]);
        let specs = vec![PageSpec::new(doc.clone(), 0), PageSpec::new(doc.clone(), 1)];

        // 1) Encrypt with AES-256 R6 + Watermark + Page Numbers + Stream Recompression + Dedup
        let opts = WriteOptions {
            encrypt: Some(EncryptConfig {
                user_password: "open-me".into(),
                owner_password: "owner-pw".into(),
                perms: crate::crypt::Permissions::default(),
            }),
            strip_metadata: true,
            strip_exif: true,
            recompress_streams: true,
            dedup_objects: true,
            downsample_dpi: None,
            watermark: Some(WatermarkConfig { text: "DRAFT".into(), ..Default::default() }),
            header_footer: Some(HeaderFooterConfig::default()),
        };
        let (enc_bytes, stats) = build_pdf_with_options(&specs, &opts).expect("build encrypted");
        assert!(stats.output_bytes > 200);

        // Wrong password fails; right password opens & extracts stamped text!
        assert!(Document::from_bytes_with(enc_bytes.clone(), "wrong").is_err());
        let opened = Document::from_bytes_with(enc_bytes, "open-me").expect("decrypt with user pw");
        assert!(!opened.needs_password());
        assert!(opened.is_encrypted());
        assert_eq!(opened.pages.count(), 2);

        let r = crate::render::Renderer::new(opened.clone());
        let p0 = opened.pages.page(&opened, 0).unwrap();
        let txt = r.text(&p0, &crate::render::Cancel::default()).unwrap();
        assert!(txt.text.contains("Hello Confidential"), "original text preserved: {:?}", txt.text);
        assert!(txt.text.contains("DRAFT"), "watermark stamped: {:?}", txt.text);
        assert!(txt.text.contains("Page 1 of 2"), "footer page number stamped: {:?}", txt.text);

        // 2) Unlock: save unencrypted copy
        let unlocked_specs = vec![PageSpec::new(opened.clone(), 0), PageSpec::new(opened.clone(), 1)];
        let plain = build_pdf(&unlocked_specs).expect("unlock save");
        let plain_doc = Document::from_bytes(plain).expect("open unlocked without password");
        assert!(!plain_doc.is_encrypted());
        assert_eq!(plain_doc.pages.count(), 2);
    }
}
