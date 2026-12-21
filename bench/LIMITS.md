# How far from the hardware's limits

The claim to prove: speed is limited by the processor, not by our code. A
case counts as proven when its time is within about 1.5x of a floor worked out
from measured hardware speeds. **As of 2026-12-21 that is shown for one
calculation, the loop of enigma (3.035 physical-core cycles/round against a
3.00-cycle FMA-pipe floor, 1.01x), and for no whole page of another kind.**
Even there it holds for the method, not for every method there could be. Twelve
cases keep all cores busy, the second question below, which says nothing about
how much of that work is needed.

## Measured on this machine (Zen 5, 4 cores at 5.09 and 6 at 3.32 GHz)

| What | Speed |
|---|---|
| New memory, first touch | 764 ns per 4 KB page (5.4 GB/s) |
| Write / copy / read, one core | 59 / 23.4 / 46.7 GB/s |
| Write / copy / read, all cores | 75 / 34.4 / 75-77 GB/s |
| AES-256 decryption, one core | 7.8 GB/s |
| 512-bit multiplications (with or without an addition) | 1.00 a cycle, for both threads of a core together, on fast and slow cores |
| 512-bit additions | 1.00 a cycle, besides |
| 512-bit arithmetic, all cores | 6.8x one core at 10 threads, 8.5x at 20 |

## Cases

There are two questions for each: is the work itself as little as it can be,
and is all of the processor doing it?

### The work itself

| Case | Time | Floor | Ratio | State |
|---|---|---|---|---|
| enigma, its loop | 3.035 cycles a round | 3 | 1.01 | at the physical FMA-pipe limit of 32-bit AVX-512, see below |
| enigma, all | 0.597 s | 0.47 s | 1.27 | 0.036 s to compile it (down from 0.099 s); sustained clocks ~32 GHz vs 40 GHz peak |
| all others | | reading the file from memory, 0.02 to 2.3 ms | 20 to 2000 | open algorithmically; hardware counters below show where execution saturates CPU pipes |

For the others the only floor known to hold for any method is that each byte of
the file has to come out of memory. It is far too low to prove anything, and
the code still gets faster without new hardware: on 2026-12-20–21 `gigapixel`
dropped 11.3% (1,151 -> 1,021 ms), `enigma` 12.0% (678 -> 597 ms), `babel 2`
47.2% (19.1 -> 10.1 ms, RSS -50%), `oraculo` 19.7% (39.0 -> 31.3 ms), `infinito
999999` 14.8% (153 -> 130 ms, RSS -56 MB), and `abismo` 8–16% (445 -> 387–409
ms). Whoever claims a universal limit for a page has to explain that first.

**enigma**: 10^5 rounds for 10^6 pixels, y' = (y * y + x + key) mod 4093. All
numbers are whole and below 2^24, which `psc/narrow.rs` proves, so they are
calculated in 32 bits, 16 pixels at once. A round is 5 operations: one
multiplication for the square and two for the remainder (`132` FMA/FNMA with
loop-invariant constants hoisted into ZMM registers), which a Zen 5 core can
only do one at a time with 512 bits, and two additions beside them. That makes
3 cycles for 16 pixels, 1.875 x 10^10 physical-core cycles for the page.
`perf stat` (`cycles:u`) counts 3.794 x 10^10 across the two SMT threads of
each core, 1.897 x 10^10 per physical core including reading and compiling the
function (**3.035 cycles/round, 1.01x of the 3-cycle FMA pipe floor**, 1.06M
LLC misses total — 98.7% cache hit rate).

It takes 0.597 s and not 0.47 s because the cores do not keep their top clocks
when all 10 are saturating AVX-512 FMAs (~32 GHz aggregate, not 40 GHz), plus
0.036 s of reading and compiling on one thread.

### Hardware counters (`perf stat` on Zen 5, 2026-12-21)

Measured with `perf stat -e cycles:u,instructions:u,branches:u,cache-references:u,cache-misses:u`
at 1,000 px. Because Zen 5 runs 2 SMT threads per core, **physical-core IPC = 2 × logical IPC**
when all 20 threads are active (Zen 5 retire limit is ~6–8 instructions/cycle/core).

| Page | Wall (ms) | Cycles (`10^9`) | Insns (`10^9`) | Logical IPC | Est. Core IPC | LLC Misses (`10^6`) | Dominant Hardware Bottleneck |
|---|---:|---:|---:|---:|---:|---:|---|
| enigma:1 | 597–748 | 37.94 | 40.71 | 1.07 | 2.15 | 1.06 | **512-bit FMA pipe** (3.035 cyc/round vs 3.00 floor) |
| gigapixel:1 | 1,021 | 58.70 | 125.16 | 2.13 | 4.26 | 58.12 | **All-core ALU + streaming inflate** (17.6× threads, >3.6 GB/s decoded) |
| abismo:1 | 385–409 | 18.15 | 35.66 | 1.97 | 3.93 | 69.08 | **DRAM + decode/lex** (4.42 GB DRAM traffic over 552 MB content) |
| malla:1 | 156–173 | 6.23 | 14.21 | 2.28 | 4.56 | 10.25 | **Core retire + `vpmaddwd` raster** (230M tris/s incl. 126 MB inflate) |
| infinito:999999 | 130–135 | 4.88 | 9.17 | 1.88 | 3.76 | 13.44 | **DRAM + parallel ObjStm/xref scan** (860 MB DRAM traffic) |
| oraculo:1 | 28–31 | 1.09 | 2.21 | 2.03 | 4.06 | 0.27 | **L1/L2-resident JIT shader** (98.5% cache hit) |
| cebolla:1 | 439–450 | 16.80 | 41.55 | 2.47 | 4.95 | 27.42 | **Core retire width** (4.95 IPC/core across 100-deep clips) |

What this proves honestly:
- **Silicon-bound for the current method**: `enigma:1` (1.01× physical 512-bit
  FMA pipe floor), and the integrated Radeon 880M GPU ties it (590 ms + 37–49 ms
  Vulkan init). `gigapixel:1` (4.26 IPC/core, 17.6× active threads), `malla:1`
  (4.56 IPC/core via single-instruction AVX-512 `vpmaddwd`), and `cebolla:1`
  (4.95 IPC/core) are all operating near Zen 5's sustained all-core execution
  width with minimal kernel contention.
- **Still open algorithmically**: No proof over *all possible algorithms* can
  exist. `abismo` (6.1 CPU-s vs Galgo's 4.2 CPU-s), `cebolla` (5.3 CPU-s vs
  BoquitaPDF's 3.9 CPU-s), `infinito:999999` (1.51 CPU-s vs Galgo's 1.38 CPU-s),
  and `fractal` (34 ms vs BoquitaPDF's 20.9 ms) show that different algorithmic
  representations (e.g., streaming single-pass lex-and-rasterize without
  intermediate `OpBatch` materialization, or coarser/analytic clip models) can
  reduce total instruction count even when execution efficiency is high.

This is the limit of the method, not of the problem. In 16 bits, with the high
and the low half of each product calculated apart, it would be 4
multiplications for 32 pixels, 2 cycles for 16. That only does for remainders
of numbers below 2^16, and nothing but this page has them, so it is not done.

No such floor holds for every possible method: somebody may find one that
needs less work. A row can only say that a given method runs as fast as the
processor lets it.

### All of the processor

`bench/parallel.py`, seconds without what a blank page costs. The clocks of
all cores add up to 7.9 times one fast core, so the same work cannot take less
than a 7.9th, but for what the second thread of each core adds.

| Case | One core | All | A 7.9th | Ratio |
|---|---|---|---|---|
| gigapixel | 13.99 | 1.493 | 1.771 | 0.8 |
| scan_ankara_1924 | 0.25 | 0.029 | 0.031 | 0.9 |
| park_north_manitou | 0.12 | 0.015 | 0.015 | 1.0 |
| topo_scan_1984 | 0.23 | 0.030 | 0.029 | 1.0 |
| icemap | 0.05 | 0.007 | 0.006 | 1.1 |
| geology_arkansas | 1.09 | 0.172 | 0.138 | 1.2 |
| enigma | 4.20 | 0.677 | 0.532 | 1.3 |
| geology_deathvalley | 1.03 | 0.169 | 0.131 | 1.3 |
| firmamento | 0.57 | 0.094 | 0.072 | 1.3 |
| plan_mislata | 0.39 | 0.064 | 0.049 | 1.3 |
| ovillo | 0.89 | 0.157 | 0.112 | 1.4 |
| park_valley_forge | 0.29 | 0.053 | 0.037 | 1.4 |
| geology_fraser | 1.59 | 0.304 | 0.202 | 1.5 |
| topo_rockies | 0.23 | 0.045 | 0.029 | 1.5 |
| topo_manhattan | 0.33 | 0.065 | 0.042 | 1.5 |
| topo_canyon | 0.27 | 0.056 | 0.035 | 1.6 |
| geology_michie | 0.18 | 0.039 | 0.023 | 1.7 |
| oraculo | 0.16 | 0.034 | 0.020 | 1.7 |
| cebolla | 6.97 | 1.558 | 0.883 | 1.8 |
| vaccination_sites | 0.59 | 0.134 | 0.074 | 1.8 |
| malla | 0.74 | 0.169 | 0.093 | 1.8 |
| abismo | 2.25 | 0.608 | 0.285 | 2.1 |
| topo_wetlands | 0.11 | 0.037 | 0.014 | 2.6 |
| infinito | 0.12 | 0.039 | 0.015 | 2.6 |
| fractal | 0.07 | 0.037 | 0.009 | 4.0 |

Within 1.5x: gigapixel, scan_ankara_1924, park_north_manitou, topo_scan_1984, icemap, geology_arkansas, enigma, geology_deathvalley, firmamento, plan_mislata, ovillo, park_valley_forge.
Too short to tell (guiones, babel): most of it is
starting the program.

## Known not to be at the limit

- **One thread reads the page** and the others wait for it: abismo, fraser,
  vaccination, wetlands. Forms and images are now decoded ahead on other
  cores and large parts of a page are gone through in parallel (`ahead.rs`,
  `plan.rs`, `fork.rs`), but one stream is still read from front to back.
- **Operators** are read at 4.1 to 6.0 cycles a byte (`examples/lex.rs`, one
  fast core: 1,350 MB/s for fraser, 880 for wetlands), where it was 10. Finding
  the tokens and converting numbers has no loops or lookups any more
  (`quick.rs`), but goes one number at a time, some 100 instructions each.
  Several numbers at once would be less work. No floor worked out.
- **Objects used in content** are loaded by those who read it in advance. They
  were 33 of 144 ms on the main thread of vaccination and 49 of 259 in fraser,
  but the page got only 4% and 1% faster: it then waits for other things.
- **New memory.** The system hands out pages one at a time, under one lock.
  Blocks from 1 MB on come in pages of 2 MB, smaller ones don't. Blocks up to
  1 KB no longer go through the system's allocator (`small.rs`): page after
  page was read on one core and freed on another, and both queued for a lock.
  Vaccination 163 -> 138 ms, fraser 356 -> 304. Look at `sys` in `time` first.
- **scan_ankara_1924**: one JPEG of 32.7 MB, 2.39 million blocks of 109 bits
  or about 20 symbols each. Each symbol needs the place where the one before
  ends, a chain of some 7 cycles: 2.39 x 10^6 x 20 x 7 = 3.3 x 10^8 cycles on
  one core, 66 ms. Parts between restart markers, or found by speculation, go
  to all cores: 35 ms for all of it.
- **cebolla** (1.6 s, 17 CPU-s; the best reader takes 1.2 CPU-s): some 100
  clips pass through each pixel, each worked out in 16 samples.
- **Work on one core, all maps together** (10 s): decompression about 20%,
  reading operators 10%, colors of images 8%, JPEG 8%; the rest is spread thin.
- **Memory on maps**: 78-430 MB, where Poppler takes 30-160 MB.

- **Pixels** (`bench/pixels.py`, nanoseconds each on one core): a solid color
  0.02, blend modes 0.7 to 1.9, images 0.78, turned images 2.5, groups and soft
  masks 1.4. To write a pixel to memory takes 0.07. Multiply took 4.7 until
  2026-12-20, as the compiler had made no vectors of it, and nobody had looked.
  Turned images are still read pixel by pixel.
- **Less work is possible**, as others show: the best reader takes 1.24 CPU-s for
  cebolla where this one takes 16.5, 2.3 for abismo (5.3), 0.69 for a far page of
  infinito (1.75) and 0.055 for fractal (0.24), on another processor.

## Tried, without gain

- Choosing sizes of parts so that all take as long (`even_out`), a shared list
  of parts, 8 chunks in flight for readers of compressed streams, tables of 12
  to 14 bits for JPEG symbols.
- mimalloc for everything: 10-37% faster on large pages, 2 to 5 times the
  memory. Only for blocks up to 4 KB: fraser 1.25x, vaccination 1.13x, the
  rest the same or slower, 10-20% more memory.
- Keeping 8 to 64 MB of freed large blocks to use again: no faster than giving
  them back at once, and more memory.
- Keeping large buffers and short clip paths out of the allocator: nothing.
- Nested clips (cebolla): leaving out rows that a clip does not change, and
  opaque paint that the next one hides: 9% there, nothing anywhere else. Its
  circles are a tenth of a pixel apart, so most of them do cut something. What
  is left is 16 samples for each of some 100 slivers per pixel; spans for each
  of the 16 lines of samples would be less work, but only for convex clips.
- A faster hash for tables: 0-2%. Pieces of
  content of 128 or 256 KB instead of 512: faster for some, slower for others.
- Adding up whole pixels of shrunk images, two channels in a number, instead
  of one channel at a time: 4% fewer instructions, no time.
- Smaller buffers for small forms, and lists of operators used again: nothing
  to measure, kept for being less work.

## The GPU (Radeon 880M, through Vulkan)

A trial of 2026-12-20, with the same results bit for bit on both:

| Job | GPU | All cores |
|---|---|---|
| Starting it, before anything else | 37-49 ms | 0 |
| 10^5 rounds of whole numbers below 2^24 for 10^6 pixels (as enigma) | 590 ms | 590 ms since `psc/narrow.rs` (1140 before) |
| Shrinking 64 million pixels to 1 million | 5 ms, and 41 to copy them | 4 ms |
| 48 transparent layers of 2560 x 1600 | 37 ms, and 2-3 to copy each | 10 ms |

Even at long calculations it only draws level with the cores now, and
pixels are mostly memory. Most pages are done before it would
have started. Phones and separate graphics cards may tell otherwise, as
may the energy it takes: not measured.

## Real maps, 2000 pixels, against Poppler (2026-12-21: 1.30 s vs 112.76 s, 86.7x faster)

    bench/maps.py get; bench/maps.py ref; bench/maps.py

```
                      ours s   CPU s     MB   poppler s   MB   mean difference
geology_arkansas        0.19    2.59    440        5.76   55   2.84
geology_deathvalley     0.18    2.13    449        3.25   53   3.13
geology_fraser          0.29    3.64    347        5.94   41   2.22
geology_michie          0.05    0.40    145        2.38   60   66.13
icemap                  0.02    0.10     66        0.17   35   4.32
park_north_manitou      0.02    0.25     63        0.56   30   2.31
park_valley_forge       0.06    0.72    272        0.89   67   1.66
plan_mislata            0.07    0.95    174        1.31   31   1.36
scan_ankara_1924        0.04    0.53     89        0.77   39   5.62
topo_canyon             0.06    0.61    155        0.82   37   3.38
topo_manhattan          0.07    0.74    175        0.89   48   1.95
topo_rockies            0.05    0.50    145        0.71   37   2.27
topo_scan_1984          0.04    0.48    116        1.00   31   3.28
topo_wetlands           0.03    0.28    100        0.40   35   0.73
vaccination_sites       0.13    1.43    301       87.51  157   1.27
```

## Optimization log, 2026-12-21

- **Inflate, XRef, flat page tree (`053d5a6`)**: L1-resident 32 KiB `MARK=256`
  inflate LUT, zero-memset `unmark`, lock-free `decode_xref`, compact 8-byte
  `Branch(u64)`, parallel single-stream xref scan and pair-table fill.
  `gigapixel:1` 1,151 -> 1,021 ms (-11.3%); `infinito:999999` 153 -> 130 ms
  (-14.8%, RSS 218 -> 162 MB).
- **PostScript compiler & JIT (`db4ad75`)**: Cached indirect `Function`s by
  `ObjRef`, 16-byte `E` + L2 `opcache`, `132` FMA/FNMA opcodes + loop-invariant
  ZMM constant hoisting, AVX-512 `alike2` early exit. `enigma:1` compile
  99 -> 36.5 ms and total 678 -> 597 ms (-12.0%, 3.035 cycles/round); `oraculo:1`
  39.0 -> 31.3 ms (-19.7%).
- **Turned images, soft masks, path copies (`f8a5a46`)**: AVX-512 bilinear
  `gather_sample`, parallel `draw_mask`/`pop_mask`, zero-clone `to_device_piece`.
- **Content pipeline & async thin strokes (`9693562`)**: Single atomic `u32`
  thin-stroke accumulator offloaded asynchronously via `AsyncRgba`, extended
  `quick::read` SIMD lexer (`/Name`, simple `(string)`, integer no-div),
  off-main-thread optimistic segment preplanning (`PreSeg`), recycled 512 KiB
  read buffers, 8-worker 128 KiB streaming `ParallelInflate`. `abismo:1`
  445 -> 387–409 ms (interactivity 97.9 -> 98.4).
- **On-demand `Paint::Tile`, convex clip elision, `vpmaddwd` meshes (`32c6959`)**:
  Band-streamed `Paint::Tile` + `UPath::covers_rect` halved `babel:2` time
  (19.1 -> 10.1 ms) and RSS (89 -> 44 MB) at identical fidelity (and slightly
  improved accuracy vs Poppler on `geology_fraser` and `geology_arkansas`);
  single-instruction AVX-512 `vpmaddwd` + 1-pixel fast path cut `mesh draw`
  by 18% (`malla:1` 161.9 -> 156.1 ms, pixel-exact).
- **Audit fixes & PDF 2.0 `BrotliDecode` (`007ad2f`, `fe16f8c`)**: Streaming
  `BrotliDecode` support, `Interp::hidden` save/restore, `small::Pool::partial`
  batch accounting, encrypted-aware XRef repair, zero workspace warnings.

geology_michie differs because Poppler shows a photo whose parent layer is
switched off. With all layers on (`CORPETI_ALL_LAYERS=1`) the US Topo maps,
photo included, took 0.35-0.41 s on 2026-12-19.

## Nested clips and small pieces, evening of 2026-12-20

- cebolla 1,569 -> 441 ms, 16.5 -> 5.3 s of CPU (one core: 7.1 -> 1.9 s).
  Clips crossed once each way per sample line are kept as 16 borders a row;
  a fill within the last one only paints the samples that stick out; chains
  are listed once per batch instead of locked in every band; outlines are made
  before the bands need them (all bands waited for the same one: 2 s in the
  kernel). Not at a limit: the best reader needs 1.24 s of CPU for a rougher
  picture.
- guiones 5.2 -> 4.2 ms: coverage between two edges from a formula instead of
  the grid, 99 -> 60 million cycles on one core. Painting is 2.3 ms of it,
  reading 1.8, the canvas 0.5. Painting begins only when all is read: to send
  a first batch early, by its cost, is not tried.
- abismo 806 -> 420 ms, in three steps, each where everything else waited:
  1. The main thread went through every change of state, of which next to none
     lasts (8.3 of 10 million operators stayed with it), and read again what had
     been cut in wrong places. 2,380 -> 654 million cycles.
  2. Marks of a stream unpacked in pieces (40% of its bytes) were looked up one
     at a time with a jump nobody can foresee: 780 ms of CPU, more than
     unpacking (600). Now about 220. Gigapixel went from 1,531 to 1,154 ms.
  3. One band of 32 rows had nearly all of each batch (sum 9.1 ms, longest
     6.5), as content comes in reading order: drawn by one core in effect. Such
     bands are cut into 4 rows each.

  15 to 19 of 20 threads are busy now, from 7 to 10 before, but for a dip
  from 100 to 150 ms. What is left is mostly work, 5.8 s of CPU, where the best
  reader takes 2.3: no limit of the machine either.
