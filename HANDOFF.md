# corpeti-pdf — handoff notes

Last updated 2026-12-18. Written so another agent can resume without the
original conversation.

## 1. Goal and ground rules

The user's goal is "the most optimized PDF reader in the world".

- Language: Rust. Engines may be written from scratch where that wins.
- Baseline before adding features: open **any** PDF with:
  - little or no RAM;
  - little or no CPU;
  - near-zero load time, even for a 100 GB PDF with recursive vector graphics;
  - zero lag while navigating.
- Platforms, in order: this machine first (AMD Ryzen AI 9 365, Zen 5,
  AVX-512, 10C/20T, 61 GB, Fedora), then x86-64 and ARM on Linux, macOS,
  Windows and especially **Android**.

**Honesty point still owed to the user:** "0 load time" is impossible in the
strict sense.

- Open is O(1) only when the xref is intact.
- A broken or missing xref needs a repair scan. That scan is now about
  0.02 s for 2 GB because stream bodies are skipped, but it is still O(file).
- Long incremental-update chains need O(#revisions).

### Rules

- **Benchmark fairness:** the pdf-arena regenerates its PDFs with random
  seeds. Never tailor code to an arena file, seed or generator style. Every
  optimization must be generic.
- **Privacy:**
  - Personal PDFs in `~/Downloads` and `~/Documents` (payslips, invoices,
    work history and so on) may only be read in place for testing.
  - Never copy them into the repo, commit them, or quote them in commit
    messages.
  - Committed fixtures must be synthetic. `.gitignore` blocks `*.pdf`.
  - Never put the user's email or personal details into external requests.
- **Git:** local repo, no remote. Commit messages end with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- **Machine state:** the laptop is often on battery (powersave governor,
  ~600 MHz). Absolute timings then drift about 2× slower. Compare A/B runs
  back to back, and never benchmark two things concurrently.
- **Profiling:** `perf` is blocked. Use these instead:
  - `CORPETI_TRACE=1`: phase timings.
  - `CORPETI_OPPROF=1`: time per operator at content depth 0.

## 2. Layout

The workspace `Cargo.toml` has two crates. `.cargo/config.toml` sets
`target-cpu=native`.

- `crates/core` is the library `corpeti_core`.
- `crates/corpeti` is the CLI.

### `crates/core/src`

| File | Purpose |
|---|---|
| `lib.rs` | module list; `trace(name, Instant)` (printed with `CORPETI_TRACE`) |
| `document.rs` | `Document::open` (mmap `Source`); `load_xref_chain` and `repair_with`; object cache; object-stream LRU; `stream_reader` / `stream_raw`; `SharedBytes`; `Source::release` (MADV_DONTNEED on consumed ranges) |
| `xref.rs` | `Section` (Table, Stream, Map); `Xref::get` (newest section first); `for_each_live`; `compact()` folds runs of small incremental sections into one map |
| `parse.rs`, `object.rs` | lexer/parser; `Object`, `Dict` (vec of pairs), `Stream`, `StreamData::File{offset,len}` |
| `pages.rs` | lazy page tree, O(log n) page lookup without walking everything |
| `filters.rs` | Flate (zlib-rs one-shot for ≥ 64 KB, own `inflate_small` below), LZW, ASCII85/Hex, RunLength, predictors; `decode_bytes`; `apply_chain` |
| `inflate.rs` | own deflate decoder plus **parallel inflate** (block-boundary finder, u16 marker windows, in-order validation, sequential fallback). Reader mode is `ParallelInflate` (implements `Read`). Sink mode is `inflate_parallel_each(data, chunk, sink, release, stop)` |
| `crypt.rs` | RC4 / AES-128 / AES-256 (R6) |
| `content.rs` | content-stream lexer; `OpStream` trait; `produce` / `PipedOps` lex on a producer thread for contents ≥ 256 KB |
| `image.rs` | `decode_image` and `decode_image_cancellable`; `RowConv`; box-filter downsampling while decoding; `convert_parallel` (sink-mode parallel inflate plus parallel downsample for big Flate images); JPEG, JPX and JBIG2 |
| `color.rs`, `function.rs` | colour spaces, PDF functions (types 0, 2, 3, 4) |
| `ps.rs`, `psc.rs` | PostScript calculator: interpreter, and `psc`, which compiles to SSA with loop rerolling and Brent cycle detection |
| `shading.rs` | shading types 1–7 (type 4 strip bug fixed); `TriRaster` samples pixel centres only (see failures) |
| `font/` | own CFF engine (`cff.rs`), Type 1, TrueType, Type 3, CMaps, encodings, std14 substitutes; `Font.uid` for glyph caching |
| `render/mod.rs` | `Renderer`; `Cancel`; `ResourceCache` (image LRU, `ImpostorCache` 256 MB, `GlyphCache` 64 MB) |
| `render/interp.rs` | content interpreter, listed below |
| `render/canvas.rs` | layer stack over tiny-skia `Pixmap`s, listed below |
| `render/raster.rs` | exact signed-area accumulation rasterizer: parallel 16-row bands, Area and Density modes, thin-stroke deposit; `is_single_convex` |
| `render/path.rs` | `UPath` (user-space path; `Seg` is 56 bytes) |

What `render/interp.rs` handles:

- `fill_path`, in order: tiny convex path; more than 20k segments goes to the
  accumulation raster; otherwise tiny-skia.
- Strokes.
- Glyph cache path.
- `draw_form`: groups, the impostor cache for isolated groups, and knockout.
- Patterns: per-copy save/restore and exact deep-zoom tiling.
- Images, shadings, soft masks.

What `render/canvas.rs` handles:

- clip masks;
- soft masks (`MaskBuild` / `pop_mask`);
- `blend_solid_coverage`, which has a fast path for opaque runs;
- `fill_coverage`;
- knockout (`ko_begin` / `ko_end`, uncommitted, see §5).

### CLI `crates/corpeti/src/main.rs`

- `corpeti render <pdf> <page> <out.ppm> <side_px>` renders one page to fit
  `side_px`.
- `corpeti arena <pdf> <side> <prefix> <pages...>` is the pdf-arena adapter
  protocol. It writes JSON lines (`paso: abrir/pagina`) and `prefix_pN.ppm`.
- `corpeti info <pdf>`.
- `corpeti bench-inflate <pdf>` compares zlib-rs, own sequential and own
  parallel inflate.

### Examples (`cargo run --release --example X`)

- `lexbench`: decode plus lex throughput.
- `canceltest <pdf> <page> <ms>`: cancellation latency.
- `cffcheck`.
- `fontdump`.

### Environment switches

| Variable | Effect |
|---|---|
| `CORPETI_TRACE=1` | phase timings |
| `CORPETI_OPPROF=1` | per-operator profile |
| `CORPETI_NO_GLYPHCACHE` | disable the glyph cache |
| `CORPETI_NO_PINFLATE` | disable parallel stream inflate |
| `CORPETI_INFLATE_CHUNK=<bytes>` | image parallel chunk size (default 2 MB) |

## 3. Benchmarks and how to run them

Build with `cargo build --release`. Tests: `cargo test --release` (13 tests,
inflate among them).

### a) pdf-arena (external)

- Clone: `~/projects/corpeti-bench/pdf-arena`.
- Generated PDFs: `~/projects/corpeti-bench/arena-out/singularidad_*.pdf`.
- Run:
  ```
  bench/arena.sh ~/projects/corpeti-bench/arena-out <outdir> 120 [names]
  python3 bench/arena_diff.py <outdir> ~/projects/corpeti-bench/pdf-arena/out/medidas
  ```

Numbers on battery, 2026-12-18:

| Case | Time | RSS |
|---|---|---|
| fractal | 0.19 s | |
| gigapixel | 3.1 s | 627 MB |
| abismo | 2.9 s | 658 MB (1.65 s on AC) |
| malla | 4.8 s | |
| infinito | 0.92 s | 825 MB |
| babel | 0.24 s | |
| guiones | 0.14 s | |
| oraculo | 0.35 s | |
| ovillo | 0.44 s | |

Reference diffs (mean, lower is better) must not regress:

| Page | Mean diff |
|---|---|
| babel_p1 | 8.309 |
| babel_p2 | 7.059 |
| oraculo_p1 | 0.036 |
| guiones_p1 | 2.832 |
| ovillo_p1 | 0.782 |

### b) Real-document regression vs poppler

Run `python3 bench/compare.py <outdir> $(cat bench/sys_set.txt)`. It covers
24 pages of system documentation PDFs. Average the first column. The current
mean is **3.34**; keep it at or below that.

### c) Own synthetic stress suite (the user's idea)

The generator is `bench/gen/synth.py` (`--seed`, `--scale`).

| Case | Contents |
|---|---|
| revisions | 100k incremental xref-stream updates |
| broken | 2 GB, all xref offsets +7 |
| missing | 2 GB, no xref or trailer |
| fonts | 30k embedded TrueType / CFF / Type 3 fonts on one page |
| blend | 10-deep groups, luminosity masks, all 16 blend modes, knockout |
| images | thousands of JPEG / JPX / JBIG2 images |
| aes | AES-256 R6 encrypted streams |
| meshes | shading types 4, 5, 6, 7 |

- Full-scale files: `~/projects/corpeti-bench/synth/synth_*.pdf`.
- Compare against poppler and gs:
  ```
  python3 bench/synth_run.py ~/projects/corpeti-bench/synth <outdir> --side 1000 --timeout 120
  ```
  This takes about 25 minutes. It prints time, RSS and pairwise mean diffs,
  and saves `*_cmp.png`.

Full-scale results before the repair and xref fixes:

| Case | corpeti | poppler | gs | Note |
|---|---|---|---|---|
| aes | 8.1 s | 27.7 s | 24.9 s | |
| blend | 0.43 s | 1.1 s | 1.5 s | |
| broken | 0.19 s, 2 GB RSS | 8.9 s | 22 s | now 0.02 s, 15 MB |
| fonts | 3.7 s, 594 MB | 5.3 s, 279 MB | 6.8 s, 1 GB | |
| images | 0.86 s | 0.75 s | 0.9 s | |
| meshes p1 | 0.31 s | timeout | 3.1 s | |
| meshes p3/p4 | 7.9 s | 12.8 s | 31.9 s | |
| missing | 0.19 s | error | 29 s | now 0.02 s, 15 MB |
| revisions | 0.27 s, 390 MB | 2.7 s | 11.7 s | now 0.20 s, 76 MB |

### d) Ground-truth validators (new, uncommitted)

Engines disagree among themselves, so judge against truth instead.

- `python3 bench/gen/validate_images.py target/release/corpeti <workdir> [n]`
  places one image per page at native size and compares against the
  generator's pixels (JBIG2) or PIL's decode (JPEG, JPX).
  - corpeti: **exact (0.000)** on all three codecs.
  - poppler: wrong on JBIG2 (diff 28).
  - gs (jbig2dec) agrees with corpeti bit for bit.
  - The large c-p diff on the images case is therefore poppler's fault.
- `python3 bench/gen/validate_blend.py target/release/corpeti <workdir>`
  checks the PDF 32000 §11.3–11.6 formulas on flat colours: 16 blend modes,
  isolated and non-isolated groups, knockout, and luminosity soft masks with
  BC.
  - gs passes everything (max error 2.5).
  - Before the uncommitted work, corpeti failed Hue/Color pair 2 (error 10.5)
    and knockout overlap (51).

## 4. Commit history

| Commit | Contents |
|---|---|
| `53efc28` | core |
| `a58fb97` | renderer |
| `8c62a42` | psc, deep-zoom tiling |
| `1d3a521` | accumulation raster, impostor and glyph caches, pipelined lexing |
| `febfac0` | own deflate, parallel inflate, parallel image downsample |
| `972c45a` | synthetic suite, type 4 mesh fix |
| `39f51dc` | fast repair (skips stream bodies by verified `/Length`, releases memory); long xref chains (no 10k cap; decoded while walking; release behind; `Xref::compact`); small-stream own inflate |
| `fdee3a7` | render cancel reaches parallel image decode (~35 ms stop instead of 3.3 s) |

## 5. Latest work: verify and finish

1. **Knockout groups** (`canvas.rs`, `interp.rs`). Builds, but **not yet
   validated**. What it does:
   - `Layer.knockout`, `set_knockout`, `ko_begin(region)` / `ko_end(save, opacity)`.
   - Every public draw (`blend_solid_coverage`, `fill_coverage`,
     `fill_path`, `stroke_path`, `draw_buffer`, `pop_group`) saves the
     pixels under the element, clears them to transparent, draws, then lerps
     old toward new by shape, where shape = alpha / constant opacity.
   - `draw_form` now pushes a layer for `/K true` groups.
   - `render_impostor` sets knockout on its own canvas (`group_knockout()` helper).

   Status: **validated**. `validate_blend.py` knockout overlap went from
   51 to 0.8, and all knockout and isolation checks pass. It was committed
   **without** re-running the arena diffs and `sys_set`. Do that first.

   Known approximations:
   - Non-isolated knockout uses a transparent backdrop. This is correct for
     Normal blends inside.
   - Soft-mask alpha is treated as shape.
2. **Hue/Color blend bug.** The root cause is in tiny-skia 0.11.4
   `src/pipeline/highp.rs` `clip_color`: it tests `mx >= 0` where Skia and
   the spec use `mn < 0` (`if mn < 0 { l + (c-l)*l/(l-mn) }`).

   Planned fix: vendor tiny-skia into `third_party/tiny-skia` (BSD-3, keep
   its LICENSE), fix that line, and add
   `[patch.crates-io] tiny-skia = { path = "third_party/tiny-skia" }`. Then
   re-run `validate_blend.py` and expect Hue/Color pair 2 to drop from 10.5
   to under 3.
3. **`bench/gen/synth.py`:** the JBIG2 end-of-page segment (type 49) was
   removed. PDF 32000 §7.4.7 forbids it in embedded streams. Regenerate the
   images case if needed: `python3 bench/gen/synth.py --only images ...`
   (check the script's argparse for exact flags).
4. Validators and `.gitignore` (`__pycache__`) are committed. Remaining
   corpeti failures in `validate_blend.py`: only Hue/Color pair 2
   (10.5 / 6.5), which is item 2.

## 6. Known failure points (by priority)

1. **Type 4–7 mesh anti-aliasing.** `TriRaster` samples pixel centres only,
   so sub-pixel triangles vanish. corpeti is the outlier on the meshes case
   (small scale: c-p 8.1, c-g 6.2, p-g 2.9).

   Fix: use `raster.rs` area coverage as the triangle mask, with Gouraud
   colour. This also likely affects arena malla.
2. **Memory vs the "little to no RAM" baseline:**
   - infinito 825 MB (an open-and-navigate case, so the worst one);
   - abismo 658 MB;
   - gigapixel 627 MB;
   - fonts 594 MB (poppler 279 MB).

   Trace infinito first: flat page index? object cache? objstm cache?
   Reader-mode parallel inflate holds about 4 × 1 MB chunks plus windows.
3. **The aes case is raster-bound, not crypto-bound.** About 99% of the time
   goes to `f` with 60k large triangles. That points to big-fill overdraw:
   the accumulation resolve loop is unvectorized, and tiny-skia is 2.3×
   faster than our exact-area raster on big convex fills, so the ≤ 24 px
   limit stays. To measure crypto on its own, use `lexbench` on the aes file
   or shrink its geometry in synth.
4. **Non-isolated groups** with alpha or blend are rendered as isolated
   layers, which is an approximation.
5. **Compact path memory:** `UPath` `Seg` is 56 bytes, which hurts on huge
   paths.
6. **Revisions open is 0.20 s for 100k updates,** O(N) by nature of the
   `/Prev` chain. A possible improvement is a persistent sidecar index
   cache, or lazily walking older sections only on lookup misses.
7. Glyph cache vs poppler on real documents: OK (delta −2.5). Babel p1/p2
   diffs (8.3 / 7.1) are the largest arena diffs and were never root-caused.

## 7. Pending roadmap

- Finish §5, then re-run the full synth suite and update the table.
- Mesh AA (§6.1); memory work (§6.2); overdraw and large-fill speed
  (vectorize the resolve loop, AVX-512).
- Faster deflate block finder (parallel inflate is about 1.7–2.8 GB/s now;
  sequential is about 300–414 MB/s).
- Speed up malla and infinito.
- **Viewer GUI** (winit + softbuffer): progressive/tiled rendering, cancel on
  navigation, prefetch neighbouring pages, a tile cache.
- **Portability:**
  - ARM NEON paths;
  - macOS and Windows (`Source::release` is unix-only; Windows needs
    `VirtualUnlock`/`DiscardVirtualMemory` or `OfferVirtualMemory`);
  - **Android** (NDK build, no `target-cpu=native` in release artifacts; use
    runtime feature detection).
- Make bench paths `~`-relative and not hard-coded.

## 8. Workflow tips

- Always check, before committing:
  - arena diffs (§3a);
  - `sys_set` mean ≤ 3.34 (§3b);
  - `cargo test --release`;
  - the relevant validator (§3d).
- When a speed change risks output changes, compare PPMs bit for bit
  (`cmp`) against the previous build.
- Rayon is used for rendering. Parallel inflate deliberately uses scoped
  std threads to avoid deadlocking inside the rayon pool.
- Tiny-work parallelism loses: fanning out xref-stream decoding over rayon
  was 8× slower than sequential at about 0.5 µs per item.
