# Proposal: A Non-Biased, Multi-Dimensional PDF Reader Benchmark (`PDF-Bench`)

## 1. Why Existing PDF Benchmarks Are Biased

Current PDF benchmarks — including PDF Arena, pdf.js regression suites, and ad-hoc single-engine timing scripts — each suffer from structural biases that reward specialized architectures or overfit optimizations:

1. **Pathological-only skew**: Pure singularity/stress benchmarks (e.g., 10^5-iteration PostScript shaders, 1M-page linked lists, 100-deep circular clips) heavily reward bespoke fast paths (JIT compilers, flat-tree indexes, sub-pixel dash averaging) while barely measuring everyday reading bottlenecks like CJK/complex-script typography, Type 1/CFF/TrueType hinting, ICC CMYK color conversion, JBIG2/JPX/CCITT scanned archives, or incremental interactive scrolling.
2. **Single-machine / cross-architecture distortion**: Publishing numbers from one CPU (e.g., Apple M1 Pro) mixes algorithmic efficiency with microarchitectural advantages (memory bandwidth, AVX-512 vs NEON, P/E-core ratio, thermal envelope).
3. **Single-reference fidelity bias**: Comparing pixels against a single engine (e.g., Poppler or MuPDF) penalizes another reader whenever the reference itself has a bug (such as unsupported PDF 2.0 filters, broken ICC profiles, or non-standard overprint/knockout handling).
4. **Cold-process-only vs long-lived-viewer blind spot**: Spawning a fresh CLI process per page rewards tiny startup footprints and hides font/image/tile cache reuse, background prefetch, cancellation latency, and memory leaks over 100-page browsing sessions.
5. **Wall-time-only blindness**: Measuring only wall clock hides 20-core brute-force energy waste (CPU-seconds) and 2 GB RAM spikes that crash mobile devices or starve laptops on battery.
6. **Overfitting to fixed seeds or one generator style**: Fixed files or a single Python generator produce distinctive syntax/object patterns that readers can accidentally or intentionally specialize for.

---

## 2. Design Principles for a Non-Biased Benchmark

1. **Dual-Corpus Structure (50% Real-World Existing PDFs + 50% Parametric Synthetic Suite)**: Neither real files nor synthetic microbenchmarks can game the overall score alone.
2. **Hidden Rotating Seeds + Multi-Producer Diversity**: Synthetic suites use rotating per-run seeds AND multiple independent PDF writers (raw PDF, Cairo, Skia, LaTeX/pdfTeX, Typst, ReportLab) to prevent syntax-pattern overfitting.
3. **Multi-Reference Consensus Arbiter**: Pixel fidelity is scored against a **3-of-4 independent reference consensus** (`Ghostscript` + `PDFium` + `MuPDF` + `Poppler`, plus analytical ground truth for synthetic primitives). Pixels where the references themselves disagree by > Δ are masked out of the error metric so legitimate anti-aliasing or unspecified PDF ambiguities never penalize any reader.
4. **Orthogonal Multi-Dimensional Vector Scoring**: Never collapse everything into a single opaque number without showing the full radar/profile across **8 independent dimensions**:
   1. Cold Single-Page Latency (CLI / thumbnailer)
   2. Interactive Viewer Responsiveness (scroll, jump, continuous zoom, cancellation)
   3. Sustained Multi-Page Throughput (pages/s & MPix/s)
   4. Compute & Energy Efficiency (CPU-seconds & Joules via RAPL/powermetrics)
   5. Memory Efficiency (Peak RSS, steady-state RSS, MB/MPix)
   6. Visual Fidelity (consensus SSIM + ΔE2000 / L1 + p99 tail error)
   7. Text, Search & Structure Accuracy (Unicode extraction, reading order, bounding boxes, outline/links)
   8. Conformance, Security & Resilience (ISO 32000-1/2 features, hostile/fuzzed inputs under ASan/UBSan + strict RSS/CPU ulimits)
5. **Strict Hardware & Thermal Hygiene**: Same machine, interleaved round-robin execution (`A, B, C, A, B, C`) with thermal cooldown checks, fixed CPU governor/power profile, page-cache-controlled cold AND warm runs, and mandatory reporting of single-thread (`1 core`) alongside all-core (`N cores`) results.

---

## 3. Corpus Architecture

### Track A: Curated Real-World Existing PDFs (~120 public, freely licensed documents)

Stratified across **10 real-world document domains** (12 documents per domain, pinned by SHA-256 and public mirror URLs, with a locked public subset and a rotating held-out subset):

| Domain | Representative Public Sources | Primary Engine Stress |
|---|---|---|
| **A1. Scientific & Academic Papers** | arXiv (LaTeX/XeTeX/LuaTeX/Typst), dense math, vector plots, embedded Type 1/CFF/OpenType | Glyph caching, small vector plots, text extraction & math Ligatures/ToUnicode |
| **A2. Cartography, GIS & CAD Plans** | USGS US Topo & Geologic Maps, NPS park maps, municipal CAD/PGOU blueprints, OpenStreetMap PDFs | Millions of vector strokes/fills, Optional Content Groups (OCG layers), large tiled orthoimagery, pattern fills |
| **A3. Scanned Books & Archival OCR** | Internet Archive / Library of Congress / historical maps (JBIG2, CCITT G4, JPEG2000/JPX, MRC layers, invisible OCR text) | Image codec throughput, multi-layer MRC compositing, invisible `Tr 3` text extraction |
| **A4. Print-Production Magazines & Brochures** | PDF/X-4 press samples, Ghent Workgroup (GWG) test suite | CMYK/Lab/DeviceN/Separation/ICC color management, knockout/isolated transparency groups, soft masks, all 16 blend modes, overprint |
| **A5. Long Technical Manuals & Specifications** | ISO 32000-1/2, Intel/ARM architecture manuals (2,000–5,000+ pages) | Lazy open time, deep outline/bookmark trees, random page jump, full-document search, memory growth over 500-page scroll |
| **A6. Multilingual & Complex-Script Documents** | CJK (CIDFont Type 0/2, vertical writing modes), Arabic/Hebrew RTL, Devanagari/Thai, mixed-script UN/EU treaties | CID/CMap decoding, vertical glyph metrics, fallback fonts, Unicode Bidi/NFC text extraction |
| **A7. Business Reports, Spreadsheets & Forms** | SEC 10-K filings, tax/government AcroForms, annotation-heavy legal briefs | Dense tables/hairlines, widget/annotation appearance streams (`/AP` and synthesized fallback), Form XObject reuse |
| **A8. PDF 2.0 & Modern Extensions** | PDF Association PDF 2.0 test files, Brotli-compressed prototypes, black-point compensation, AES-256 R6 encrypted PDFs | Modern spec coverage (`BrotliDecode`, AES-256 R6, `/UseBlackPtComp`, UTF-8 metadata) |
| **A9. Real-World Broken & Incremental PDFs** | Public corpus from pdf.js / PDFBox / Poppler / Ghostscript bug trackers (corrupt XRefs, incremental updates, non-standard whitespace, missing `/Length`) | Graceful recovery without crashing or returning blank pages |
| **A10. Web-Print & Office Exports** | Chrome/Firefox Print-to-PDF, LibreOffice, Google Docs, Word, Figma/Canva exports | Real-world quirks: huge inline clip stacks, redundant `q/Q` wrappers, SVG-to-PDF gradients & masks, subsetted TrueType fonts |

### Track B: Parametric Synthetic Suite (12 Orthogonal Micro & Stress Axes)

Each synthetic test is generated cleanly at 3 scale tiers — **Small (typical)**, **Medium (heavy)**, **Extreme (stress)** — using **randomized seeds and varied syntax formatting** (streams vs inline, compressed vs raw, varied whitespace/comments) so no reader can signature-match a test:

| Axis | What It Isolates | Scaling Parameter (`Small / Med / Extreme`) |
|---|---|---|
| **B1. Stream Decompression & Filtering** | Flate, Flate+PNG predictors, Brotli, LZW, ASCII85, AES-256 | 1 MB / 32 MB / 256 MB stream |
| **B2. Object Graph & Page Tree Indexing** | Balanced vs skewed/linear page trees, ObjStm density, incremental XRef chains | 1k / 50k / 500k pages |
| **B3. Content Lexing & State Machine** | High-density operators, deep `q/Q` nesting, ExtGState/color/font churn | 50k / 1M / 10M ops |
| **B4. Vector Path Fill & Anti-Aliasing** | Non-zero & even-odd fills, complex self-intersecting cubics, tiny sub-pixel polygons, abutting seam test | 1k / 100k / 2M segments |
| **B5. Stroking, Joins, Caps & Dashes** | Hairlines, thick miter/round/bevel joins, dense sub-pixel & visible dashes | 1k / 100k / 1M segments |
| **B6. Clipping & Transparency Stacks** | Deep nested non-rectangular clips, isolated vs knockout groups, luminance/alpha soft masks, all 16 blend modes | Depth 4 / 32 / 128 |
| **B7. Image Decoding & Resampling** | Giant downsampled raster, rotated/skewed bilinear images, 10k sprite/tiled images, JPEG/JPX/JBIG2/CCITT | 4 MP / 64 MP / 400 MP |
| **B8. Patterns (Tiling & Shading)** | Axis-aligned & rotated tiling, nested tiling patterns, Type 1–7 shadings (Coons/Tensor/Lattice meshes) | 10k / 500k / 10M mesh tris |
| **B9. PostScript Functions (Type 0/2/3/4)** | Type 4 calculator shadings, transfer/tint functions, multi-channel LUTs | 10 / 1k / 50k ops/px |
| **B10. Typography & Text Pipeline** | Dense multi-font pages, Type 1/CFF/TrueType/Type 3/CID fonts, rotated/sheared glyphs, text search & selection | 5k / 50k / 250k glyphs |
| **B11. Interactive Workload Replay** | Long-lived process executing realistic UI event script: open -> rapid scroll 50 pages -> random jump -> pinch-zoom 0.5x..8x -> cancel mid-render -> full-text search | Fixed 60 Hz (16.7 ms) & 120 Hz (8.3 ms) frame budgets |
| **B12. Hostile & Fuzz Resilience** | Zip bombs, recursive XObjects/patterns, 2^31 image dimensions, NaN/Inf matrices, truncated/mutated streams (200 corpus files) | Strict 2 GB RSS + 10 s/file limit; ASan/UBSan pass |

---

## 4. Measurement Protocol & Anti-Bias Controls

1. **Two Execution Modes**:
   - **Batch/CLI Mode**: Fresh process per task (cold page-cache run + 5 warm interleaved runs, reporting median, p95, and IQR).
   - **Persistent/Viewer Mode**: Single long-lived engine process via a simple JSON-lines IPC adapter (`open`, `render`, `cancel`, `text`, `search`, `close`) measuring warm cache effectiveness, cancellation latency (`< 5 ms` target), and RSS after closing documents (leak detection).
2. **Thread-Scaling Controls**:
   - Every reader is measured at **1 thread** (`taskset -c 0` / thread-cap env) AND **all threads** (default). Reporting both exposes single-thread algorithmic efficiency separately from multi-core scaling.
3. **Thermal & Noise Discipline**:
   - Interleaved round-robin order (`reader_1, reader_2, ..., reader_k` per test case, randomized order per round) so thermal drift affects all readers symmetrically.
   - Wait until CPU package temperature / clock returns within 2% of idle baseline between heavy tiers, or record effective frequency (`perf stat cycles / wall_time`) alongside every run.
4. **Hardware Roofline Context**:
   - Record machine calibration once per run (DRAM read/write/copy GB/s, first-touch page-fault ns, SIMD FMA throughput, single-core inflate MB/s) so readers can be compared not only against each other, but against the host silicon's physical ceilings.
5. **Memory & Energy Accounting**:
   - Track Peak RSS (`ru_maxrss` / cgroup `memory.peak`), RSS growth over 200 sequential pages, total CPU-seconds (`user + sys`), and package energy (Joules via Linux `powercap`/RAPL or macOS `powermetrics`).

---

## 5. Multi-Dimensional Scoring & Reporting

Rather than hiding tradeoffs behind one arbitrary weighted average, `PDF-Bench` publishes:

1. **An 8-Axis Profile Card per Reader** (each axis normalized 0–100 with transparent formulas):
   - **Cold Latency Score**: Geometric mean ratio to best valid reader on Track A + B single-page cold/warm runs (capped at 10x penalty for timeouts so one outlier cannot dominate).
   - **Interactive UX Score**: Fraction of UI events meeting frame budgets (scroll <= 16.7 ms, jump <= 50 ms, 4K zoom <= 33 ms, mid-render cancel <= 5 ms, heavy page <= 300 ms).
   - **Throughput Score**: Geometric mean pages/s across multi-page real manuals & scanned books.
   - **Efficiency Score**: Geometric mean of `(1 / CPU-seconds)` and `(1 / Joules)` — rewards doing less work, not just burning more cores.
   - **Memory Score**: Geometric mean of `(1 / Peak RSS)` across Track A + B, with hard penalty for exceeding 2x document-proportional bounds or leaking across `close`.
   - **Fidelity Score**: Consensus-masked pixel accuracy across all valid pages (combining perceptual ΔE2000/SSIM for natural/scanned pages and strict L1 + p99 pixel error for vector/UI/conformance pages).
   - **Text & Structure Score**: Normalized Levenshtein similarity + word-order F1 + bounding-box IoU against verified ground truth on Track A1/A5/A6/A7 + B10.
   - **Conformance & Safety Score**: Pass rate on ISO 32000-1/2 conformance suite (including PDF 2.0) × hostile/fuzz survival rate (0 crashes, 0 hangs, 0 OOMs, 0 sanitizer errors).
2. **Pareto Frontier Views**:
   - *Latency vs Memory* (identifies best desktop vs mobile/embedded engines)
   - *Wall Time vs CPU-Seconds* (separates algorithmic superiority from thread count)
   - *Speed vs Visual Fidelity* (exposes engines that cheat speed by dropping accuracy)
3. **Full Reproducibility Bundle**:
   - Open-source generator + Docker/Nix harness, pinned dataset manifest with SHA-256 hashes, raw JSONL measurements + hardware telemetry, and automated diff-image galleries for every pixel discrepancy.

## Built so far

`bench/session.py` is the interactive part (B11), for Corpeti only: it drives
the app itself, without a window, through opening, scrolling 50 pages, 20
jumps, 20 jumps without waiting, zooming in steps to about 9x and back, a
pinch and panning at 4x, twice over, at 60 frames a second and 2880x1800. It
reports how long frames took, what was blank or blurry meanwhile, how long it
took until all was sharp, and memory at rest after each round. Results are in
`session_results.json`. Not in it: search, other readers, and handing frames
to the screen.
