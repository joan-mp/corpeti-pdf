# How far from the hardware's limits

The claim to prove: speed is limited by the processor, not by our code. A
case counts as proven when its time is within about 1.5x of a floor worked out
from measured hardware speeds. **As of 2026-12-19 that is
shown for one case, enigma.**

## Measured on this machine (Zen 5, 4 cores at 5.09 and 6 at 3.32 GHz)

| What | Speed |
|---|---|
| New memory, first touch | 764 ns per 4 KB page (5.4 GB/s) |
| Write / copy / read, one core | 59 / 23.4 / 46.7 GB/s |
| Write / copy / read, all cores | 75 / 34.4 / 75-77 GB/s |
| AES-256 decryption, one core | 7.8 GB/s |
| 512-bit arithmetic, all cores | 6.8x one core at 10 threads, 8.5x at 20 |

## Cases

There are two questions for each: is the work itself as little as it can be,
and is all of the processor doing it?

### The work itself

| Case | Time | Floor | Ratio | State |
|---|---|---|---|---|
| enigma | 1.25 s | 0.93 s | 1.35 | shown for this method, see below |
| all others | | not worked out | | open |

**enigma**: 10^5 rounds for 10^6 pixels. A round is 5 operations, 3 of which
need the multiplier, and a core does one such 512-bit operation per cycle: 3
cycles for 8 pixels. 10^5 x 10^6 / 8 x 3 = 3.75 x 10^10 cycles, at 40.3 GHz
over all cores: 0.93 s. In single precision, with the remainder taken less
often, the floor itself might be about half.

No such floor holds for every possible method: somebody may find one that
needs less work. A row can only say that a given method runs as fast as the
processor lets it.

### All of the processor

`bench/parallel.py`, seconds without what a blank page costs. The clocks of
all cores add up to 7.9 times one fast core, so the same work cannot take less
than a 7.9th, but for what the second thread of each core adds.

| Case | One core | All | A 7.9th | Ratio |
|---|---|---|---|---|
| gigapixel | 17.34 | 1.994 | 2.195 | 0.9 |
| enigma | 8.05 | 1.232 | 1.019 | 1.2 |
| firmamento | 0.57 | 0.095 | 0.073 | 1.3 |
| ovillo | 0.88 | 0.170 | 0.111 | 1.5 |
| geology_arkansas | 1.83 | 0.377 | 0.232 | 1.6 |
| oraculo | 0.17 | 0.037 | 0.022 | 1.7 |
| topo_scan_1984 | 0.52 | 0.113 | 0.066 | 1.7 |
| plan_mislata | 0.52 | 0.114 | 0.066 | 1.7 |
| malla | 0.80 | 0.175 | 0.101 | 1.7 |
| park_north_manitou | 0.27 | 0.060 | 0.034 | 1.8 |
| cebolla | 7.19 | 1.605 | 0.910 | 1.8 |
| geology_deathvalley | 1.41 | 0.324 | 0.178 | 1.8 |
| topo_rockies | 0.26 | 0.064 | 0.033 | 2.0 |
| topo_manhattan | 0.38 | 0.098 | 0.048 | 2.1 |
| topo_canyon | 0.30 | 0.080 | 0.038 | 2.1 |
| abismo | 2.37 | 0.638 | 0.300 | 2.1 |
| infinito | 0.14 | 0.042 | 0.018 | 2.3 |
| topo_wetlands | 0.12 | 0.037 | 0.015 | 2.5 |
| park_valley_forge | 0.50 | 0.163 | 0.063 | 2.6 |
| geology_fraser | 1.79 | 0.666 | 0.227 | 2.9 |
| vaccination_sites | 0.76 | 0.307 | 0.096 | 3.2 |
| fractal | 0.08 | 0.035 | 0.010 | 3.6 |
| geology_michie | 0.21 | 0.127 | 0.026 | 4.9 |
| scan_ankara_1924 | 0.29 | 0.231 | 0.036 | 6.4 |
| babel:2 | 0.06 | 0.063 | 0.007 | 8.4 |

Within 1.5x: gigapixel, enigma, firmamento. Too short to tell (guiones, babel, icemap): most of
it is starting the program.

## Known not to be at the limit

- **One thread reads the page** and the others wait for it: fraser,
  vaccination, abismo, michie. Forms that are about to be drawn could be
  decoded and read ahead on other cores, and fonts loaded there.
- **New memory.** The system hands out pages one at a time, under one lock:
  on babel p2, 20 threads spent 1.06 s on what takes one of them 0.04 s.
  Blocks from 1 MB on now come in pages of 2 MB (`alloc.rs`); smaller ones
  still don't. Look at `sys` in `time` before anything else.
- **scan_ankara_1924**: one JPEG without a way to read it in parts, as far as
  our decoder goes. Reading Huffman codes speculatively could get past that.
- **babel p2**: patterns are put together for all they cover, not for what
  shows.
- **cebolla** (1.6 s, 17 CPU-s): every ring is worked out in every band, though
  only a few of 240 per pixel show.
- **Work on one core, all maps together** (10 s): decompression about 20%,
  reading operators 10%, colors of images 8%, JPEG 8%; the rest is spread thin.
- **Memory on maps**: 70-700 MB, where Poppler takes 30-160 MB.

## Tried, without gain

- mimalloc for everything: 10-37% faster on large pages, 2 to 5 times the
  memory. Only for blocks up to 4 KB: fraser 1.25x, vaccination 1.13x, the
  rest the same or slower, 10-20% more memory.
- Keeping large buffers and short clip paths out of the allocator: nothing.
- Nested clips (cebolla): leaving out rows that a clip does not change, and
  opaque paint that the next one hides: 9% there, nothing anywhere else. Its
  circles are a tenth of a pixel apart, so most of them do cut something. What
  is left is 16 samples for each of some 100 slivers per pixel; spans for each
  of the 16 lines of samples would be less work, but only for convex clips.
- Smaller buffers for small forms, and lists of operators used again: nothing
  to measure, kept for being less work.

## Real maps, 2000 pixels, against Poppler

    bench/maps.py get; bench/maps.py ref; bench/maps.py

```
                      ours s   CPU s     MB   poppler s   MB   mean difference
geology_arkansas        0.38    3.99    422        5.76   55   2.84
geology_deathvalley     0.34    3.18    661        3.25   53   3.13
geology_fraser          0.66    5.42    413        5.94   41   2.08
geology_michie          0.14    0.39    150        2.38   60   66.13
icemap                  0.03    0.13     72        0.17   35   4.32
park_north_manitou      0.07    0.92    204        0.56   30   1.77
park_valley_forge       0.18    1.06    704        0.89   67   1.66
plan_mislata            0.11    1.38    127        1.31   31   1.36
scan_ankara_1924        0.24    0.39    242        0.77   39   5.62
topo_canyon             0.08    0.69    125        0.82   37   3.38
topo_manhattan          0.11    0.86    146        0.89   48   1.95
topo_rockies            0.07    0.58    125        0.71   37   2.27
topo_scan_1984          0.12    1.76    257        1.00   31   2.87
topo_wetlands           0.05    0.23     86        0.40   35   0.73
vaccination_sites       0.32    1.86    362       87.51  157   1.31
```

geology_michie differs because Poppler shows a photo whose parent layer is
switched off. With all layers on (`CORPETI_ALL_LAYERS=1`) the US Topo maps,
photo included, take 0.35-0.41 s.
