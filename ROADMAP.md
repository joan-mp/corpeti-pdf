# Corpeti Feature Roadmap

A living checklist for Corpeti PDF & Markdown — designed to keep the UI calm and uncluttered while bringing paid-grade PDF & technical writing capabilities **100% locally, offline, and at native Rust speed**.

> Tip: Open this file in `corpeti-pdf` to click checkboxes directly in Read mode, then press `Ctrl+S` to save.

---

## Completed Foundation

- [x] High-speed pure-Rust PDF engine (`corpeti-core`) — #1 on PDF Arena & `PDF-Bench`
- [x] Interactive PDF Optional Content Group (**Layers**) panel in left sidebar (`F9`)
- [x] Markdown **Read**, **Edit**, and live **Split** preview with bidirectional synchronized scrolling & kinetic inertia
- [x] Native pure-Rust **LaTeX math** renderer (`amsmath`, `mathtools`, `amssymb`, `xcolor`, `cancel`, `physics`, `mhchem`, `siunitx`, and document-wide `\newcommand`/`\def`/`\DeclareMathOperator`)
- [x] Full-parity **Markdown reader** — local/remote PNG, JPEG & SVG/badge rendering with background cache, full CommonMark + GFM (YAML frontmatter, reference links/images, GitHub/Obsidian callouts, footnotes, collapsible `<details>`, inline HTML & entities, autolinks, definition lists), pure-Rust syntax highlighting + one-click `Copy`, native **Mermaid** diagrams (`flowchart`/`sequenceDiagram`), vector emoji fallback, weighted tables, and active TOC section highlight
- [x] Linux XDG desktop registration (`Open With…` for PDF and Markdown)

---

## 1. Page Tools *(iLovePDF / Smallpdf Toolkit)*

- [x] **Merge PDFs**: combine multiple PDFs into one output file (viewer & `corpeti merge`)
- [x] **Split & Extract Pages**: export ranges (e.g., `1-3, 7, 10-12`), burst all pages, or split by outline chapter (`corpeti split`)
- [x] **Page Thumbnail Sidebar**: hiddable left-bar page thumbnail strip (`F9`) with lazy background rendering, aspect-accurate previews, active-page highlight, and click-to-jump
- [x] **Page Organizer (Thumbnail Grid)**: drag to reorder pages, drag or copy/paste pages across windows, drop PDFs to insert, delete, duplicate, rotate individual pages (`90°/180°/270°`), and undo/redo (`Ctrl+Z`/`Ctrl+Y`)
- [ ] **Crop Margins**: trim excess white borders per page or across the whole document
- [ ] **Export Pages to Images**: render selected pages to PNG / JPEG / WebP at custom DPI (`corpeti export`)
- [ ] **Images → PDF**: pack a folder of images/scans into a single PDF

---

## 2. Annotations, Forms & Signing *(Acrobat Pro / PDF Expert)*

- [x] **Text Markup**: highlight, underline, and strikethrough saved as standard ISO PDF annotations
- [x] **Sticky Notes & Free-Text**: place comments or type text directly onto a page
- [x] **Freehand Ink & Shapes**: pen drawing, arrows, rectangles, and circles
- [x] **Interactive AcroForms**: fill text fields, toggle checkboxes/radios, pick dropdowns, and save filled PDFs cleanly
- [x] **Sign PDF**: draw or import a signature, store locally, place/resize on any page, and optionally flatten into page content

---

## 3. Privacy, Redaction & Security *(Acrobat Pro / iLovePDF Pro)*

- [x] **True Permanent Redaction**: permanently remove underlying text glyphs, vector paths, and raster pixels under redacted regions (not just a black box overlay)
- [x] **Metadata Inspector & Scrubber**: inspect and strip Author, Producer, XMP history, and embedded image EXIF/GPS metadata
- [x] **Protect PDF**: encrypt with AES-256 (R6) password and permission flags (`corpeti protect`)
- [x] **Unlock PDF**: save an unencrypted copy of a password-protected PDF once unlocked (`corpeti unlock`)

---

## 4. Optimization, Watermarks & Conversion

- [x] **Compress / Optimize PDF**: recompress streams, deduplicate shared fonts/images/objects, and optionally downsample oversized raster scans (`corpeti compress`)
- [x] **Markdown → PDF Export**: export any Markdown + LaTeX document directly to a crisp searchable PDF (reusing the native Markdown & math layout engine)
- [x] **PDF → Markdown Extraction**: reconstruct headings, bold/italic, paragraphs, and tables from a PDF into editable Markdown (`corpeti pdf2md` & Document Studio)
- [x] **Watermarks, Page Numbers & Headers/Footers**: stamp custom text/opacity/angle watermarks or `"Page X of Y"` numbering across pages (`corpeti stamp` & live-preview Document Studio)
- [x] **Visual & Text PDF Diff**: compare two PDF versions side-by-side or with pixel-overlay highlighting of added, removed, and moved content (`corpeti diff` & interactive Diff View)

---

## 5. Power Reading & Technical Extras

- [x] **Floating Cross-Reference Hover Previews**: hovering over internal PDF links (citations, equations, figures, tables, footnotes, or sections) renders a crisp floating preview card of the target page region right beside the cursor without losing your reading position
- [x] **Two-Page Spread & Split-Document PDF View**: read two pages side-by-side, or split one PDF to reference figures/tables while reading another section
- [x] **DjVu Document Support**: native DjVu reader with fast background page rendering, bookmarks/outline, and text layer selection/search
- [ ] **Smart Dark / Sepia Reading Mode**: invert page background and text ink for night reading while preserving natural photo/image colors
- [ ] **Map & Blueprint Measurement Tool**: calibrated distance and area ruler (pairs with PDF Layers for GIS maps and CAD plans)
- [ ] **Local Offline OCR** *(optional `tesseract` hook)*: add an invisible searchable text layer to scanned image-only PDFs

---

## 6. Architecture & Clean UX

- [ ] **Quiet Command Palette (`Ctrl+Shift+P`)**: surface document tools without bloating the 44 px header bar
- [ ] **Shared `crates/markdown` crate** *(when adding `corpeti md2pdf`)*: share the Markdown + LaTeX engine cleanly between `corpeti-viewer` and `corpeti` CLI while keeping `corpeti-core` a lean PDF-only engine
