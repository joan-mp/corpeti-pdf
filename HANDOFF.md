# corpeti-pdf — handoff notes

Last updated 2026-12-20, evening. Written so another agent can resume without
the original conversation.

## 0. Start here

**Status.** Everything asked for so far works and is committed (local
repository, branch master, no remote); the installed viewer
(`~/.local/bin/corpeti-pdf`) is the build of commit `85b3420`. Nothing is half done.

| What | Now |
|---|---|
| PDF Arena v2, overall by its formula (our own measurement) | 98.2; next 89.3 |
| Its 15 speed tests | 3.57 s in all; next 8.32 s; first on 7, typically 1.05x the best |
| Conformance / hostile files / broken at random | 33 of 33 / 18 of 18 / 150 of 150 |
| pdf.js corpus, 1,132 files | 890 like poppler, 210 differ (many of them poppler's fault), 16 don't open (see 5. below), no panics in the engine, no hangs |
| Tests | 91 core, 19 viewer |

The arena's published times are from an Apple M1 Pro, ours from this laptop:
small leads or lags mean nothing.

**The goal in force (the user's words):** "Keep improving until you can prove
that the speed is limited by the physics of the processor architecture". Not
reached. `bench/LIMITS.md` has the argument so far: only enigma's inner loop is
shown to be at a limit of the hardware, for its method. A proof over all
possible methods cannot exist; say so plainly, and do not claim otherwise.

**Before every commit:** `bench/routine.sh` (3.5 minutes; section 3).

**What to do next,** by what it would bring:

1. abismo (420 ms, best 370; the only thing that keeps interactivity below full
   marks, which need 300). Nearly all threads are busy now, so what counts is
   less work, and these, found but not done:
   - From 100 to 150 ms only 7 to 9 threads are busy, and the main thread does
     something alone that it doesn't hand out (strokes: `stroke_with`,
     `thin_stroke_coverage`). Find out which operators, and why `next_segment`
     in `content.rs` refuses them.
   - `next_segment` is a fifth of the main thread's time. Where to divide
     depends on the content alone, so the threads that read it could work it out
     (with `light` taken as true, and gone through again if it isn't).
   - `SEGMENT` 4096 instead of 1024 saved 25 ms before the last two changes. Not
     measured since. 6 or 8 chunks unpacked at once instead of 4 bring nothing.
   - From 150 to 350 ms the 4 threads that unpack are 90% busy.
2. babel page 2 (19 ms, best 9.9), fractal (26, 18.8), far pages of infinito
   (160, 121), guiones (4.0, 1.7: begin to paint while still reading, with a
   first batch sent by its cost, never by time).
3. Turned images (2.5 ns a pixel), soft masks and groups (1.4),
   `Canvas::draw_mask` (one thread, whole layer).
4. cebolla and others take 2 to 4 times the CPU time of the best reader.
5. `BrotliDecode`, the newer compression for PDF, is missing: such files don't
   open (`Brotli-Prototype-FileA` in the corpus). Of the 16 that don't, 8 want a
   password and 5 don't open in poppler either; `PDFBOX-3148-2-fuzzed` and
   `poppler-937-0-fuzzed` do there, and were not looked at.
6. Real files: section 6. Other systems (ARM, macOS, Windows, Android): section 7.

**Beware:** a few drawing choices depend on how a page is divided into parts
(`Drawn::insert`, `used` in `interp.rs`: a form or pattern seen before is taken
from a kept picture, which is a little rougher). Giving the last operators of a
batch to the part before them changed 2,991 pixels of `geology_arkansas` by up
to 51, for the worse, and was taken back. A choice that doesn't depend on the parts would be better.

**Waiting for the user:** whether to make it the default application for PDF
files (`tools/install.sh --default`). Do not without a yes.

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

Load time has hard limits.

- Even intact compressed xref streams require work proportional to their decoded size.
- A broken or missing xref needs a repair scan. That scan is now about
  0.02 s for 2 GB because stream bodies are skipped, but it is still O(file).
- Long incremental-update chains need O(#revisions).

### Rules

- **Universality first (user, 2026-12-19).** The reader must work on any PDF,
  not score on the arena. The pdf.js corpus (§3e) and `sys_set` decide
  priorities and trade-offs; the arena only measures speed.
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
- **Profiling:** `perf record -e cycles:u` works (the `fast` profile keeps
  line tables). Also:
  - `CORPETI_TRACE=1`: phase timings.
  - `CORPETI_OPPROF=1`: time per operator at content depth 0.

## 2. Layout

The workspace `Cargo.toml` has three crates. `.cargo/config.toml` sets
`target-cpu=native`. Plain `cargo build` leaves the viewer out: use
`-p corpeti-viewer`.

- `crates/core` is the library `corpeti_core`.
- `crates/corpeti` is the CLI.
- `crates/viewer` is the window, binary `corpeti-pdf` (see below).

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
| `jpeg.rs`, `jpeg/` | own decoder for baseline JPEGs, on all cores: parts between restart markers, or found by guessing where a block begins and checking; at 1/8 to 4/8 of the size if that is enough. Exact at full size against zune-jpeg, which does progressive and odd ones |
| `plan.rs`, `render/ahead.rs`, `render/fork.rs` | several cores on one page: forms, fonts and images that will be needed are made ready, and large parts of a page are gone through at once and put together in order. Nothing may depend on who was faster |
| `crypt.rs` | RC4 / AES-128 / AES-256 (R6), with passwords (`Document::open_with`) |
| `nav.rs` | outline, links and where they lead |
| `text.rs`, `font/text.rs` | text of a page with the place of each character (`Renderer::text`): the interpreter runs the page with `Interp.text` set and draws nothing. `PageText` has words, lines, carets and `find` (ignores case, accents and line breaks). Hovering a page reads its text, so it must stay fast: forms found to have none are remembered (`ResourceCache::wordless`), text under 0.3 pt is left out |
| `content.rs` | content-stream lexer; `OpStream` trait; `produce` / `PipedOps` lex on a producer thread for contents ≥ 256 KB |
| `image.rs` | `decode_image` and `decode_image_cancellable`; `RowConv`; box-filter downsampling while decoding; `convert_parallel` (sink-mode parallel inflate plus parallel downsample for big Flate images); JPEG, JPX and JBIG2 |
| `color.rs`, `function.rs` | colour spaces, PDF functions (types 0, 2, 3, 4) |
| `quick.rs` | the fast way through numbers and operators of content, with AVX-512, SSE or neither |
| `ps.rs`, `psc.rs` | PostScript calculator: interpreter, and `psc`, which compiles to SSA with loop rerolling and Brent cycle detection; `psc/narrow.rs` proves when a loop can run in 32 bits |
| `shading.rs`, `mesh.rs` | shading types 1–3; types 4–7 with 16 samples per pixel, front to back, in parallel tiles |
| `font/` | own CFF engine (`cff.rs`), Type 1, TrueType, Type 3, CMaps, encodings, std14 substitutes; `fallback.rs` takes codes of composite fonts that are not embedded to Unicode and finds a system font; `Font.uid` for glyph caching |
| `render/mod.rs` | `Renderer`; `Cancel`; `ResourceCache` (image LRU, `ImpostorCache` 256 MB, `GlyphCache` 64 MB) |
| `render/interp.rs` | content interpreter, listed below |
| `render/fill.rs`, `render/surface.rs` | own fill engine (signed area, or 16 winding samples when subpaths wind against each other); each layer queues solid shapes and glyphs and draws them in parallel bands |
| `render/annots.rs` | annotations and form fields; makes an appearance when there is none |
| `render/layers.rs` | optional content groups and memberships |
| `render/canvas.rs` | layer stack over tiny-skia `Pixmap`s, listed below |
| `render/raster.rs` | exact signed-area accumulation rasterizer: parallel 16-row bands, Area and Density modes, thin-stroke deposit; `is_single_convex` |
| `render/path.rs` | `UPath` stores verbs and f64 points separately. Use `segments()` and `len()` in place of the old `.segs` field. |

What `render/interp.rs` handles:

- `fill_path`: more than 20k segments goes to the accumulation raster, normal
  blending to the fill engine, the rest to tiny-skia.
- Strokes. Below one pixel they are drawn one pixel wide, snapped to the grid
  when horizontal or vertical, with the square root of their width as opacity
  (chosen on the pdf.js corpus). Pattern tiles and huge paths keep exact
  coverage.
- Glyph cache path.
- `draw_form`: groups, the impostor cache for isolated groups, and knockout.
- Patterns: per-copy save/restore and exact deep-zoom tiling.
- Images, shadings, soft masks.

What `render/canvas.rs` handles:

- clip masks;
- soft masks (`MaskBuild` / `pop_mask`);
- `fill_solid` and `draw_glyph`, which queue on the layer's `Surface`;
- `fill_coverage`;
- knockout (`ko_begin` / `ko_end`, see §5).

### CLI `crates/corpeti/src/main.rs`

- `corpeti render <pdf> <page> <out.ppm> <side_px>` renders one page to fit
  `side_px`.
- `corpeti arena <pdf> <side> <prefix> <pages...>` is the pdf-arena adapter
  protocol. It writes JSON lines (`paso: abrir/pagina`) and `prefix_pN.ppm`.
- `corpeti info <pdf>`.
- `corpeti bench-inflate <pdf>` compares zlib-rs, own sequential and own
  parallel inflate.

- `corpeti text <pdf> <page>` prints the text of a page.

### Viewer `crates/viewer/src`

winit and softbuffer (Wayland shared memory), no toolkit: it draws its own
header, sidebar, search box and scrollbar.

| File | Purpose |
|---|---|
| `view.rs` | where we are: a page and an offset, so only visible pages are measured |
| `pool.rs` | two threads that draw pages, with cancel and prefetch, and one for rough pictures of slow pages (over 1 s); which of those are better drawn in tiles is told by a small sample; one that reads text; search in four, told in page order; copying |
| `app.rs` | input, modes, selection, search, drawing of everything |
| `paint.rs` | fonts, shapes, icons, highlights |
| `fling.rs` | pages go on after the fingers leave the touchpad; a function of time, no window in it |
| `pinch.rs` | touchpad pinch and resting fingers, straight from the Wayland protocol |
| `recent.rs` | recent files and their place, `~/.local/state/corpeti-pdf/recent` |
| `main.rs` | window, clipboard, test modes |

- The window must never use rayon's common threads: while they draw a page it
  would stand still until that is done (it did, for up to 10 s). To replay a
  session without a window: `corpeti-pdf --snapshot OUT.ppm 2560x1600@1 FILE
  ctrl=1 press=+++ ctrl=0 roll=120 go=500 ...`; it prints the longest frame.
- `tools/install.sh` builds and installs it in `~/.local`. Without `--default`
  the desktop entry must not list `application/pdf`: where the user has set no
  default, that alone makes it the default app.
- The clipboard connection opens after the first complete frame, not at the
  first copy: Wayland drops copies from a connection that has seen no input.
- Tests without a screen: `corpeti-pdf --snapshot OUT.ppm 1200x800@1 FILE
  [ACTION...]` with `point=X,Y`, `drag=X,Y`, `copy`, `find=TEXT`, `enter`,
  `scroll=`, `click=`, `wait=MS`... A `copy` that prints `None` may just mean
  that the drag began on blank paper: look at the picture.
- Touchpads scroll as in GTK 3, which Evince uses, flings and distances: the
  page moves `H^(2/3) / 10` pixels for each one the compositor reports (9 with
  860 pixels of height; GTK 4: 2.5). See `reach` in `fling.rs`.
- Bookmarks below closed chapters are read when those are opened
  (`nav::below`): there may be millions. They arrive after the page is shown,
  so whatever is kept drawn (`BarLook`, `SideLook`) has to know of them.
- CPU seconds go up when work is spread over the slow cores and over both
  threads of a core, though it is the same work: count instructions
  (`perf stat -e instructions:u`) before looking for what got worse.
- **Never hold a lock while drawing.** Drawing can wait for the thread pool,
  and a task there may want that same lock: with one core it hangs for sure,
  with twenty once in a while. It happened in `fork.rs`; `bench/few_cores.py`
  finds such things. Run it on everything before installing.
- `--exercise FILE` scrolls and prints frame times; `CORPETI_TRACE=1` prints
  every frame, and the place (page and part of it) it shows. `mutter
  --headless --virtual-monitor 2560x1600@120` under `dbus-run-session` gives
  a real compositor, and its `org.gnome.Mutter.RemoteDesktop` interface real
  input (`NotifyPointerAxis` with flag 1 is fingers leaving the touchpad).
- Measured (2560x1600 at 120 Hz): page complete 25–29 ms after launch, 28 MB,
  no CPU while idle, 8.3 ms between frames (worst 9.8), 0.7 ms to draw one.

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
| `CORPETI_INFLATE_CHUNK=<bytes>` | parallel image chunk size (default 512 KiB) |

## 3. Benchmarks and how to run them

**All checks at once:** `bench/routine.sh` (3.5 minutes; `quick` leaves out the
last three). It builds, and says before each step what should come out:

| Step | By itself |
|---|---|
| Unit tests | `cargo test --profile fast -p corpeti-core -p corpeti-viewer` |
| Known answers, system documents, blending, image codecs | `bench/check.sh` (uses `target/fast`: build with `cargo build --profile fast --workspace` first) |
| Pictures of 3 pages of 1,148 files (pdf.js corpus, maps, babel) against the last good build | `python3 -I bench/tools/pictures.py` |
| Arena: conformance, hostile and broken files | `python3 bench/arena_v2.py conf`, `hostil` |
| The same picture on one core as on all, 1,147 files | `python3 bench/few_cores.py target/release/corpeti` |
| The same picture whatever was drawn before, 1,540 pages | `target/release/examples/same 300 12 FILE...` |
| Without AVX-512 | `RUSTFLAGS="-C target-cpu=x86-64-v3" cargo test --profile fast --target-dir DIR -p corpeti-core` |

"The last good build" is `~/projects/corpeti-bench/work/corpeti_prev`. After a
commit: `cp target/release/corpeti ~/projects/corpeti-bench/work/corpeti_prev`.
Any page that differs has to be explained: draw both 8 times as large, shrink
that, and see which one is closer.

Then `tools/install.sh` (without `--default`) puts the viewer where the user
starts it. `cargo build --release` alone does not build it: `--workspace`.

**Speed, old against new:** `python3 bench/tools/times.py OLD NEW` (10 real maps
and 6 arena pages, medians of 9, interleaved; 2 minutes), `bench/pixels.py
OLD NEW` (ns per pixel by kind of paint), `bench/ab.py` for single files.

**Where time goes.** Build with symbols first:

```sh
CARGO_PROFILE_RELEASE_DEBUG=1 CARGO_PROFILE_RELEASE_STRIP=none \
  cargo build --release --target-dir ~/projects/corpeti-bench/work/prof
python3 bench/tools/threads.py FILE PAGE SIZE STEP_MS   # who is busy when
python3 bench/tools/main_thread.py FILE SIZE RUNS       # the main thread by function
python3 bench/tools/lines.py FILE PAGE SIZE             # source lines, one core
bench/tools/counts.sh BINARY FILE SIZE                  # cycles, instructions, stalls
```

Who waits for whom: `bench/tools/probes/probe_*.py` each write time stamps into
the sources (`time`: cutting, reading, parts; `paint`: that and each batch;
`inf`: unpacking). Commit first, run one, build into another `--target-dir`, draw a
page, and `git checkout crates` afterwards. They stop with an error if the code
they look for has changed.

`perf record --call-graph` is refused on this system; plain recording works.

### Where the files are

All outside the repository, in `~/projects/corpeti-bench` (none may be
committed):

| Folder | What | How to get it again |
|---|---|---|
| `corpus/pdfjs/test/pdfs` | pdf.js test files, 1,132 | sparse clone of mozilla/pdf.js |
| `maps` | 15 real maps and plans | `python3 bench/maps.py get` (750 MB) |
| `arena-v2` | checkout of the arena with `out/conforme`, `out/hostil` | below |
| `arena-round` | its 12 large files, of the published seed | below |
| `gen-round` | computed answers (`referencia_*.ppm`) | the arena's `medir/referencia.py` |
| `arena-out`, `pdf-arena` | an older round, which `check.sh` compares with | as they are |
| `synth` | our own stress files | section 3c |
| `work` | baseline binary, results, profiles | made by the tools |

### a) PDF Arena

Results: [bench/ARENA.md](bench/ARENA.md). Its leaderboard is data in
`arena-v2/docs/*.js`: `git -C ~/projects/corpeti-bench/arena-v2 fetch`, then
check out the newest commit to see what others do now.

```sh
python3 bench/tools/arena_round.py    # the 15 speed tests by its protocol
python3 bench/tools/arena_board.py    # next to the published ones
python3 bench/arena_v2.py inter       # interactivity
python3 bench/tools/arena_total.py    # overall score; type the last one's result in there
```

A new round has a new seed (`semilla` in `docs/datos.js`). Make its files with
`python3 generar.py todos --semilla SEED --out DIR` in the checkout, also
`conforme.py todos`, `hostil.py todos` and `generar.py pergamino`.

### b) Real documents against poppler

`python3 bench/compare.py <outdir> $(cat bench/sys_set.txt)`: 24 pages of system
documentation; the first column averages **3.241**. Part of `check.sh`.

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

### d) Ground-truth validators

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
  - Before the blend fixes, corpeti failed Hue/Color pair 2 (error 10.5)
    and knockout overlap (51).

### e) pdf.js corpus vs poppler

1,132 small PDFs from bug reports, many of them broken. They are not ours:
keep them outside the repo.

```sh
cd ~/projects/corpeti-bench/corpus   # git clone --depth 1 --sparse mozilla/pdf.js pdfjs
python3 bench/corpus.py ~/projects/corpeti-bench/corpus/pdfjs/test/pdfs \
  --work ~/projects/corpeti-bench/corpus/out     # about 30 s
```

| | 2026-12-19 first run | now |
|---|---|---|
| similar to poppler | 742 | 890 |
| different | 355 | 210 |
| panics in the engine / hangs | 3 / 0 | 0 / 0 |
| does not open (password or damaged) | 16 | 16 |

`python3 bench/arbiter.py DIR WORK` asks Ghostscript about the files where we
differ from poppler. `python3 bench/text.py DIR` compares words with pdftotext
(98 of 1131 pages share under 80%; many are poppler's fault, or text outside
the page, which we leave out).

"CRASH" in the report includes the CLI's own exit on a missing password or
page. "Different" does not mean wrong: poppler fails many JBIG2, JPEG 2000 and
non-embedded font files that we draw. Look at both images before changing
anything. Only page 1 is checked.

## 4. Commit history

`git log` has it, with the reasons for each change.

## 5. Latest work

### Real maps and one queue for everything (2026-12-19)

`bench/maps.py` fetches 15 public maps and plans (USGS, NPS, Wikimedia,
Mozilla's bug tracker) to `../corpeti-bench/maps` and compares with Poppler.
They showed what neither the arena nor the pdf.js corpus did; see
`bench/LIMITS.md` for numbers and for what is and isn't proven about limits.

- Everything goes through the queue in `render/surface.rs`: colors, pictures,
  images (`sample.rs`, read when drawn) and groups, in all blend modes
  (`blends.rs`). Clips (`clip.rs`, a tree) and soft masks are applied to what
  is drawn, never to whole pages. Left out: elements of knockout
  groups that are not opaque (`Canvas::element`). Groups that are not isolated
  blend with a copy of what is under them, taken by the batch before
  (`Surface::copy`).
- Up to three batches wait in line (`Surface::send`). Their lines are made at
  once, whoever's turn it is to be drawn.
- `alloc.rs`: blocks from 1 MB on in pages of 2 MB; both programs use it.
- `render/later.rs`: images, groups, impostors and soft masks are worked out
  on other cores while the page is read on. Tasks never wait for each other:
  rayon may give a waiting thread the work it waits for. What needs several is
  started by the last of them (`after`).
- `render/pen.rs`: strokes are queued as path and pen, and outlined where they
  are drawn. `path::flat` leaves out points that move thin lines by less than
  0.05 pixels.
- Edge samples are averaged when a batch ends, so where batches are cut
  changes some pixels a little. Compare with a finer drawing, not with the
  one before.
- After changing anything, look at times too (`bench/parallel.py`): the checks
  of pictures did not notice cebolla going from 1.6 to 41 s.
- The queue is drawn in the background while more is read.
- A surface knows which part was drawn on (`Drawn.part`); `pool.rs` relies on
  that to hand out blank pictures: whoever writes pixels another way must go
  through `Surface::px`, which marks all of it.
- Groups are drawn directly the first time, unless forms are inside.
- Upright images paint all pixels they touch: no seams between tiles.
- Images: CMYK by 16 pixels, rows added up before columns (`Shrink`).
- Freeing operands on other threads was tried: malloc's locks made it worse.
- `perf -g` is not permitted here; stopping the program with gdb at intervals
  shows stacks well enough.


- Viewer with selection, copying and search. Clips of a page no longer cut its
  annotations.
- JPEG 2000 is decoded at the resolution shown, and big images only where they
  are in sight.
- Knockout groups and the vendored tiny-skia 0.12.0 Hue/Color fix are
  committed. `validate_blend.py` now passes all checks with maximum channel
  error 2.5. Non-isolated knockout still assumes a transparent backdrop, and
  soft mask alpha is treated as shape.
- Large plain Flate xrefs use the parallel decoder with size validation.
  The block finder checks 48 candidate positions per word and filters
  invalid Huffman alphabets. Scratch buffers are scoped to one decode.
- Deep page trees retain compact branch records and pending siblings.
  Compressed objects without possible /Kids keys can skip parsing.
  Ordinary trees still resolve lazily.
- Opaque 8-bit RGB downsampling uses exact source spans. Image chunks default
  to 512 KiB and page-content chunks to 256 KiB. Only one content stream
  decoder is active per page at once.
- The renderer rejects cancelled output. Large paths store one byte per
  command plus 16 bytes per point, including cubic control points.
  Both path traversal and batched operator consumption use borrowed views.

### Afternoon of 2026-12-20

- `image.rs` converts images on all cores in batches of rows, while the next
  batch is read; masks and enlarging too.
- `hash.rs`: a fast hash for all tables of the core. Neutral to 2%.
- `render/pen.rs`, `Pen::parts`: strokes of 4,096 segments or more are cut in
  the middle of straight segments and outlined on several cores.
- `pages.rs`: trees of pages that are really lists are given up on after 8
  levels, and the index of all pages is made instead.
- `content.rs`, `Names`: who reads a piece of content in advance also loads the
  objects its names stand for. Too late is no harm: whoever draws does it then.
- `image.rs`, `Bits` and `Planes`: to shrink an image of one bit its ones are
  counted, 56 at a time; palettes and gray are looked up 64 pixels at a time
  and added up one channel after another, equal channels once. Neither makes
  pixels of four bytes first. `geology_arkansas` 278 -> 215 ms with half the
  instructions, `plan_mislata` 85 -> 74, `geology_deathvalley` 212 -> 200.
- `plan.rs`: a text can be handed out in parts. Showing text only moves the
  place for what is shown right after it; `Td`, `Tm` and the like set it anew.
- `PageContents`: pages are often cut into eight streams; the next ones, up to
  1 MB packed, are unpacked in advance on threads of their own. Twelve readers
  of content instead of six are worth it since then. `topo_wetlands` 44 -> 36
  ms, `topo_rockies` 57 -> 50. Pieces of 256 KB make vaccination 9% slower.
- `quick.rs` reads plain numbers and operators 64 bytes at a time, and leaves
  everything else to `ContentLexer::next_append`. Both have to agree on every
  bit: `reading_quickly_changes_nothing` compares them on random content. 2.2
  to 2.8 times as fast; maps take 4-9% less time and up to a third fewer
  instructions. `examples/lex.rs` times it, `examples/dump.rs` writes out
  content.
- The CLI ends with `process::exit` and frees nothing; this makes the whole
  process shorter, not the drawing.
- `geology_fraser` has 228 MB of operators. Unpacking them takes 93 ms and the
  main thread waits for them 86 ms in all; more readers or other sizes of
  pieces change nothing. Its 230 ms on the main thread are spread thin.

### Memory, evening of 2026-12-20

- `render/mod.rs`, `Glyphs`: the glyph cache is in 16 parts with locks of their
  own. Rockies and Manhattan 5% faster.
- `small.rs`: blocks up to 1 KB. A thread keeps what it frees and trades whole
  batches. `trim` gives back runs of 64 KB that are free altogether.
- `big.rs` (Linux): blocks from 2 MB on are mapped one by one where a large page
  begins, and unmapped when freed. `alloc::start`, first thing in `main`, fixes
  the thresholds of glibc, which no longer sees large blocks to learn from.
- `document.rs`, `Kept`: objects that nobody asked for again while 32 MB of
  others came are forgotten. They used to stay for good: 0.75 KB for each page
  gone through, without end. `examples/walk.rs` shows it.
- The viewer gives memory back 1.5 s after the last picture (`pool.rs`, `REST`).
- Viewer, peak while scrolling: infinito 1060 -> 705 MB, vaccination 271 -> 223.
  At rest: 435 -> 231 MB for vaccination, 107 -> 59 for Manhattan. Single pages
  in the CLI went both ways: abismo 533 -> 418, but gigapixel 341 -> 409, malla
  137 -> 184, infinito 198 -> 220.
- Still open: scrolling fast through infinito holds 450-800 MB that is in use,
  mostly layers of the size of the screen.
- `examples/same.rs SIZE PAGES FILE...` draws many pages with one document and
  compares each with a newly opened one: the only check of what caches do from
  one page to the next. Set `KEPT` to 32 KB to have everything forgotten all the
  time. It found page 2 of issue8088 shown as page 1: branches with as many
  kids as pages need not have one page in each (`pages.rs`, `descend`).
- Measure memory of the viewer several times and interleaved: the same build
  peaks anywhere between 870 and 1,390 MB on infinito.

### Vectors, night of 2026-12-20

- `simd.rs` has `F16` and `D8` with a portable half; `blends.rs`, `shading.rs`
  (`along`) and `sample.rs` (`stretch`) are written with them. Do not trust
  plain loops to become vectors: linear gradients took 0.7 or 3.3 ns a pixel
  depending on changes elsewhere. Run `bench/pixels.py OLD NEW` after changes to
  drawing. Test the portable half with `RUSTFLAGS="-C target-cpu=x86-64-v3"`.
- What is written in pieces and read as a whole makes the processor wait:
  `clip.rs`, `sixteen`.
- `surface.rs`, `cost`: blend modes and images count for what they take, so that
  layers with them go to several cores.
- `canvas.rs`, `composite`: elements of knockout groups. `draw_mask` is still
  made for the whole layer, pixel by pixel, on the main thread.
- Next: turned images (2.5 ns), soft masks and groups (1.4), then cebolla, which
  takes 13 times the work of the best reader.

## 6. Known failure points (by priority)

1. **Corpus differences not yet explained or fixed** (§3e). Known real ones:
   - substitutes wider than the PDF's widths overlap (`bug1671312_*`), and
     `issue4934` wants a system font (Impact) that we don't look for;
   - Arabic presentation forms are copied as such, so that searching for
     typed Arabic misses them;
   - not looked at yet: issue18032, issue11740_reduced, bug2082236,
     IndexedCS_negative_and_high, bug1650302_reduced, rc_annotation,
     resetform_parent, issue13316_reduced, issue19695, ThuluthFeatures,
     bug1844583, perf_transparency_groups;
   - reading the text of the 30k-font page takes 1.6 s: names are looked up one
     by one in dictionaries of 30,000 entries (`Dict::get`), also to draw it;
   - select all and copy in a huge document goes through every page, and only
     another copy stops it;
   - slow: a clip mask covers the whole page even for a small clip
     (`bug1978317`, about 1 s), `issue16263` decodes one image 40 times.
2. **Memory use** remains an issue on large images, dense paths and
   the 30k-font stress case, and abismo
   in a full-screen window (1.5 GB and 5 s at 2560x1600: nested group layers, each
   the size of what is drawn). Use the latest measurements in
   [the Arena comparison](bench/ARENA.md) for the first two.
3. **Patterns of many cells, or that blend,** are put together for the whole
   bounding box before they are drawn, while reading the page waits. Those of
   few cells go straight to the page (`paint_cells`).
4. **Non-isolated groups** with alpha or blend are rendered as isolated
   layers, which is an approximation.
5. **Fallback fonts, CMaps and CID tables come from fixed system paths.** On a
   system without them CJK text is blank. Bundle or discover them.
6. **Revisions open is 0.20 s for 100k updates,** O(N) by nature of the
   `/Prev` chain. A possible improvement is a persistent sidecar index
   cache, or lazily walking older sections only on lookup misses.

## 7. Pending roadmap

- Re-run the full three-engine synthetic suite and update the table.
- Corpus gaps (§6.1), then pages past the first; memory work (§6.2).
- Faster deflate block finder (parallel inflate is about 1.7–2.8 GB/s now;
  sequential is about 300–414 MB/s).
- The GPU pays only for long calculations per pixel (trial in LIMITS.md).
- **Viewer**: pinch and flings have not been tried with real fingers; two
  pages side by side, printing, notes and forms are missing. A GPU may pay
  on Android.
- **Portability:**
  - ARM NEON paths;
  - macOS and Windows (`Source::release` is unix-only; Windows needs
    `VirtualUnlock`/`DiscardVirtualMemory` or `OfferVirtualMemory`);
  - **Android** (NDK build, no `target-cpu=native` in release artifacts; use
    runtime feature detection).
- Make bench paths `~`-relative and not hard-coded.

## 8. Workflow tips

- Before committing: `bench/routine.sh` (§3), and the pdf.js corpus against
  poppler (§3e) after changes to what is drawn.
- When a speed change risks output changes, compare PPMs bit for bit
  (`cmp`) against the previous build.
- Rayon is used for rendering. Parallel inflate deliberately uses scoped
  std threads to avoid deadlocking inside the rayon pool.
- Tiny-work parallelism loses: fanning out xref-stream decoding over rayon
  was 8× slower than sequential at about 0.5 µs per item.

## Arena version 2, evening of 2026-12-20

The arena has conformance, stability and interactivity now: see
`bench/ARENA.md` and `bench/arena_v2.py` (checkout in
`~/projects/corpeti-bench/arena-v2`). All pass. Three hostile files were
expensive and are not any more: tables count no more entries than there are
(`xref_stream_section`, 8 s -> 1 ms), images over 2^26 pixels on a side without
a codec are left out (18 GB), blank content is dropped as it comes and streams
that swell a hundredfold are unpacked in small pieces (5.6 -> 0.3 GB).

Clips: `State` in `render/clip.rs` has `spans` (16 borders a row) until a shape
is crossed twice; `Fine::flood` holds fills back with their `Rim`; `Steps` is
the list of clips of a batch. `Shape::between` in `fill.rs` is the direct way
for rows between two edges.

Parts (`plan.rs`): `Role` says what an operator sets and looks at, `needed` which
of them have to be done to know the state after a stretch. A new operator that
changes state needs a `Role`; without one (`Any`) it is always done, which is
right but slow. `cut` in `content.rs` only cuts after real operators.
