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
| gigapixel | 17.38 | 1.958 | 2.199 | 0.9 |
| enigma | 8.07 | 1.235 | 1.022 | 1.2 |
| firmamento | 0.58 | 0.108 | 0.074 | 1.5 |
| ovillo | 0.90 | 0.166 | 0.113 | 1.5 |
| plan_mislata | 0.52 | 0.104 | 0.066 | 1.6 |
| topo_scan_1984 | 0.55 | 0.111 | 0.069 | 1.6 |
| cebolla | 7.11 | 1.581 | 0.900 | 1.8 |
| malla | 0.82 | 0.182 | 0.103 | 1.8 |
| park_north_manitou | 0.28 | 0.062 | 0.035 | 1.8 |
| geology_arkansas | 1.92 | 0.490 | 0.243 | 2.0 |
| geology_deathvalley | 1.47 | 0.383 | 0.186 | 2.1 |
| oraculo | 0.17 | 0.045 | 0.022 | 2.1 |
| abismo | 2.44 | 0.661 | 0.309 | 2.1 |
| geology_fraser | 1.88 | 0.674 | 0.238 | 2.8 |
| topo_wetlands | 0.13 | 0.051 | 0.016 | 3.1 |
| topo_canyon | 0.33 | 0.130 | 0.041 | 3.2 |
| infinito | 0.18 | 0.073 | 0.022 | 3.3 |
| topo_rockies | 0.27 | 0.112 | 0.034 | 3.3 |
| topo_manhattan | 0.41 | 0.174 | 0.052 | 3.3 |
| icemap | 0.07 | 0.031 | 0.008 | 3.7 |
| vaccination_sites | 0.87 | 0.437 | 0.111 | 4.0 |
| fractal | 0.09 | 0.052 | 0.011 | 4.6 |
| park_valley_forge | 0.59 | 0.397 | 0.075 | 5.3 |
| geology_michie | 0.24 | 0.174 | 0.030 | 5.8 |
| scan_ankara_1924 | 0.32 | 0.263 | 0.041 | 6.5 |
| babel:2 | 0.06 | 0.090 | 0.008 | 11.3 |

Within 1.5x: gigapixel, enigma, firmamento, ovillo. Too short to tell (guiones, babel): most of
it is starting the program.

## Known not to be at the limit

- **One thread reads the page** and the others wait for it: fraser,
  vaccination, abismo, the topo maps. Much of it is allocating memory.
- **park_valley_forge**: groups that are not isolated, with opacity or a blend
  mode, still stop the queue (`Canvas::make_backdrop`, `element`).
- **scan_ankara_1924**: one JPEG without a way to read it in parts, as far as
  our decoder goes. Reading Huffman codes speculatively could get past that.
- **babel p2**: patterns are put together before anything else goes on.
- **cebolla** (1.6 s, 16 CPU-s): every ring is worked out in every band, though
  only a few of 240 per pixel show.
- **Work on one core, all maps together** (10.4 s): decompression about 20%,
  reading operators 10%, colors of images 8%, JPEG 8%; the rest is spread thin.
- **Memory on maps**: 75-625 MB, where Poppler takes 30-160 MB.

## Tried, without gain

- mimalloc for everything: 10-37% faster on large pages, 2 to 5 times the
  memory. Only for blocks up to 4 KB: fraser 1.25x, vaccination 1.13x, the
  rest the same or slower, 10-20% more memory.
- Keeping large buffers and short clip paths out of the allocator: nothing.

## Real maps, 2000 pixels, against Poppler

    bench/maps.py get; bench/maps.py ref; bench/maps.py

```
                      ours s   CPU s     MB   poppler s   MB   mean difference
geology_arkansas        0.51    3.76    352        5.76   55   2.88
geology_deathvalley     0.40    3.29    625        3.25   53   3.16
geology_fraser          0.73    5.28    372        5.94   41   2.09
geology_michie          0.18    0.41    169        2.38   60   66.13
icemap                  0.04    0.14     74        0.17   35   4.32
park_north_manitou      0.08    0.98    244        0.56   30   1.77
park_valley_forge       0.43    1.09    557        0.89   67   1.71
plan_mislata            0.12    1.47    129        1.31   31   1.36
scan_ankara_1924        0.28    0.46    243        0.77   39   5.62
topo_canyon             0.14    0.59    134        0.82   37   3.38
topo_manhattan          0.18    0.70    149        0.89   48   1.95
topo_rockies            0.13    0.50    132        0.71   37   2.27
topo_scan_1984          0.13    1.86    262        1.00   31   2.87
topo_wetlands           0.07    0.24    118        0.40   35   0.73
vaccination_sites       0.45    1.53    336       87.51  157   1.31
```

geology_michie differs because Poppler shows a photo whose parent layer is
switched off. With all layers on (`CORPETI_ALL_LAYERS=1`) the US Topo maps,
photo included, take 0.35-0.41 s.
