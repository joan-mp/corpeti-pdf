<img src="crates/viewer/data/corpeti-pdf.svg" alt="Corpeti PDF logo: a black serif C on an outlined page with an amber folded corner" width="112">

# Corpeti PDF

A fast, lightweight, pure-Rust desktop reader and document studio for **PDF**, **DjVu**, and **Markdown + LaTeX** — offline, low-memory, and zero external runtime dependencies. (Only if you give it a web address does it go online, through the system's `curl`.)

## Features

- **Fast PDF & DjVu reading** — multi-threaded rendering with a 64 MB tile cache, kinetic scrolling, PDF Layers (OCGs), Two-Page Spread, Split-Document view, and floating cross-reference hover previews (`Ctrl+Click` opens target in the opposite split pane).
- **DjVu, read and written** — a decoder and encoder of our own, no DjVuLibre needed: links, marks and notes, layers (text / paper / colours), gamma, built-in thumbnails, multi-file and directory-less documents, and pages that sharpen while the file is still arriving. Edit and save as DjVu, or convert to and from PDF.
- **Page organizer** — thumbnail sidebar (`F9`) with drag-to-reorder, rotate, duplicate, delete, merge/insert PDF and DjVu, cross-window page drag or copy/paste, and range/burst/chapter split.
- **Annotations, Forms & Signing** — highlights with attached notes, underline/strikethrough, sticky notes, free-text with font/color/background styling, freehand ink, shapes (`Shift` constrains squares/circles/45° arrows/aspect ratio), interactive AcroForms, and drawn/imported signatures.
- **Document Studio (`Ctrl+Shift+T`)** — true permanent redaction, metadata & EXIF inspector/scrubber, AES-256 (R6) encryption & unlock, PDF optimization/compression, vector watermarks & page numbers with live preview, PDF ↔ Markdown conversion, and visual/text PDF diff.
- **Markdown + LaTeX editor** — Read, Edit, and synchronized Split preview with native LaTeX math, Mermaid diagrams, syntax highlighting, GFM extensions, and searchable PDF export (`Ctrl+Shift+E`).

## Install

Requires [Rust](https://rustup.rs/) (`cargo`).

```bash
git clone https://github.com/joan-mp/corpeti-pdf.git
cd corpeti-pdf

# Build and install GUI to ~/.local/bin/corpeti-pdf (registers Linux "Open With…" for PDF & Markdown)
./tools/install.sh
```

Or build manually:

```bash
cargo build --release -p corpeti-viewer   # GUI: target/release/corpeti-pdf
cargo build --release -p corpeti          # CLI: target/release/corpeti
```

### Windows (experimental)

It builds on Windows and the automated tests pass there, but nobody has tried the window itself yet. With Rust and the Visual Studio C++ build tools:

```powershell
cargo build --release -p corpeti-viewer   # target\release\corpeti-pdf.exe
```

It needs a processor with AVX2. Known gaps: no installer or file associations, and touchpad pinch and flings are not tuned. PDFs with Chinese, Japanese or Korean text whose fonts are not embedded need the `cMap` and `cidToUnicode` folders of [poppler-data](https://poppler.freedesktop.org/) in a folder `poppler` beside the program.

## Shortcuts

| Action | Shortcut |
|---|---|
| Open / Save / Save As | `Ctrl+O` / `Ctrl+S` / `Ctrl+Shift+S` |
| Pages, Contents & Layers sidebar | `F9` |
| Find | `Ctrl+F` |
| Annotate bar | `Ctrl+Shift+A` |
| Document Studio | `Ctrl+Shift+T` |
| Split View / Spread | `Ctrl+\` / `Ctrl+Shift+2` |
| New Markdown / Read–Edit / Export PDF | `Ctrl+N` / `Ctrl+E` / `Ctrl+Shift+E` |
| Zoom / Fit width / Fit page | `Ctrl++` / `Ctrl+-` / `Ctrl+1` / `Ctrl+2` |

## CLI

```bash
corpeti merge out.pdf a.pdf b.pdf:1-3
corpeti split in.pdf --pages 1-4,8 -o part.pdf
corpeti compress in.pdf out.pdf
corpeti protect in.pdf locked.pdf --user-pass secret
corpeti unlock locked.pdf plain.pdf --password secret
corpeti scrub in.pdf clean.pdf
corpeti stamp in.pdf out.pdf --watermark "DRAFT" --footer "Page {page} of {total}"
corpeti pdf2md in.pdf out.md
corpeti diff v1.pdf v2.pdf
corpeti djvu out.djvu scan.png book.pdf:1-3 old.djvu   # make, combine and edit DjVu
corpeti-pdf https://example.org/book.djvu              # read while it loads
```

## License

Dual-licensed under **MIT** or **Apache-2.0**.
