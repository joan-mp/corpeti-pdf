# How far from the hardware's limits

The claim to prove: speed is limited by the processor, not by our code. A
case counts as proven when its time is within about 1.5x of a floor worked out
from measured hardware speeds. **As of 2026-12-20 that is shown for one
calculation, the loop of enigma, and for no whole page of another kind.** Even
there it holds for the method, not for every method there could be. Twelve cases
keep all cores busy, the second question below, which says nothing about how
much of that work is needed.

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
| enigma, its loop | 3.05 cycles a round | 3 | 1.02 | at the limit of its method, see below |
| enigma, all | 0.69 s | 0.47 s | 1.5 | 0.08 s to compile it; clocks below their top |
| all others | | reading the file from memory, 0.02 to 2.3 ms | 20 to 2000 | open |

For the others the only floor known to hold for any method is that each byte of
the file has to come out of memory. It is far too low to prove anything, and
the code still gets faster without new hardware: on 2026-12-20 the work for
`geology_arkansas` fell by half, and that for `geology_fraser` by a third, in
one afternoon. Whoever claims the limit for a page has to explain that first.

**enigma**: 10^5 rounds for 10^6 pixels, y' = (y * y + x + key) mod 4093. All
numbers are whole and below 2^24, which `psc/narrow.rs` proves, so they are
calculated in 32 bits, 16 pixels at once. A round is 5 operations: one
multiplication for the square and two for the remainder, which a core can only
do one at a time with 512 bits, and two additions beside them. That makes 3
cycles for 16 pixels, 1.875 x 10^10 for the page. `perf stat` counts 3.81 x
10^10 over the two threads of each core, 1.905 x 10^10 per core with reading
and compiling the function: the multipliers do next to nothing but this.

It takes 0.59 s and not 0.47 because the cores do not keep their top clocks when all of them
are at it: 32 GHz together, not 40. Before that come 0.08 s of reading and
compiling, most of it on one thread.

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

## Real maps, 2000 pixels, against Poppler

    bench/maps.py get; bench/maps.py ref; bench/maps.py

```
                      ours s   CPU s     MB   poppler s   MB   mean difference
geology_arkansas        0.18    2.47    401        5.76   55   2.84
geology_deathvalley     0.18    2.23    428        3.25   53   3.13
geology_fraser          0.31    3.88    324        5.94   41   2.22
geology_michie          0.05    0.43    151        2.38   60   66.13
icemap                  0.02    0.13     80        0.17   35   4.32
park_north_manitou      0.03    0.28     78        0.56   30   2.31
park_valley_forge       0.06    0.75    278        0.89   67   1.66
plan_mislata            0.07    0.97    177        1.31   31   1.36
scan_ankara_1924        0.04    0.53     89        0.77   39   5.62
topo_canyon             0.06    0.61    166        0.82   37   3.38
topo_manhattan          0.07    0.77    180        0.89   48   1.95
topo_rockies            0.05    0.53    159        0.71   37   2.27
topo_scan_1984          0.04    0.51    137        1.00   31   3.28
topo_wetlands           0.04    0.28     97        0.40   35   0.73
vaccination_sites       0.14    1.44    301       87.51  157   1.33
```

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
