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
| gigapixel | 17.43 | 1.973 | 2.207 | 0.9 |
| enigma | 8.07 | 1.239 | 1.022 | 1.2 |
| firmamento | 0.58 | 0.100 | 0.073 | 1.4 |
| ovillo | 0.88 | 0.162 | 0.111 | 1.5 |
| plan_mislata | 0.52 | 0.106 | 0.066 | 1.6 |
| topo_scan_1984 | 0.53 | 0.113 | 0.067 | 1.7 |
| cebolla | 7.16 | 1.596 | 0.906 | 1.8 |
| malla | 0.81 | 0.180 | 0.102 | 1.8 |
| park_north_manitou | 0.27 | 0.062 | 0.034 | 1.8 |
| oraculo | 0.16 | 0.037 | 0.020 | 1.8 |
| topo_canyon | 0.30 | 0.070 | 0.038 | 1.9 |
| geology_deathvalley | 1.44 | 0.354 | 0.182 | 1.9 |
| geology_arkansas | 1.85 | 0.459 | 0.234 | 2.0 |
| topo_rockies | 0.26 | 0.068 | 0.032 | 2.1 |
| abismo | 2.40 | 0.660 | 0.304 | 2.2 |
| topo_manhattan | 0.36 | 0.099 | 0.046 | 2.2 |
| infinito | 0.15 | 0.050 | 0.019 | 2.7 |
| topo_wetlands | 0.11 | 0.038 | 0.014 | 2.7 |
| geology_fraser | 1.81 | 0.653 | 0.229 | 2.9 |
| vaccination_sites | 0.76 | 0.322 | 0.096 | 3.4 |
| fractal | 0.08 | 0.037 | 0.010 | 3.8 |
| icemap | 0.06 | 0.033 | 0.007 | 4.5 |
| park_valley_forge | 0.59 | 0.413 | 0.075 | 5.5 |
| geology_michie | 0.22 | 0.161 | 0.028 | 5.7 |
| scan_ankara_1924 | 0.32 | 0.260 | 0.040 | 6.5 |
| babel:2 | 0.06 | 0.080 | 0.008 | 10.5 |

Within 1.5x: gigapixel, enigma, firmamento, ovillo. Too short to tell (guiones, babel): most of
it is starting the program.

## Known not to be at the limit

- **One thread reads the page** and the others wait for it: fraser,
  abismo, michie. Much of it is allocating memory.
- **A batch waits for the one before it**, also to make its lines, which only
  its drawing has to (`Surface::send`). One huge stroke or path is still
  worked out by one core: vaccination, the topo maps.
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
geology_arkansas        0.48    4.26    358        5.76   55   2.84
geology_deathvalley     0.37    3.38    598        3.25   53   3.13
geology_fraser          0.65    5.44    401        5.94   41   2.08
geology_michie          0.17    0.42    168        2.38   60   66.13
icemap                  0.03    0.14     74        0.17   35   4.32
park_north_manitou      0.08    0.97    236        0.56   30   1.77
park_valley_forge       0.42    1.08    572        0.89   67   1.71
plan_mislata            0.13    1.53    129        1.31   31   1.36
scan_ankara_1924        0.27    0.45    242        0.77   39   5.62
topo_canyon             0.08    0.75    125        0.82   37   3.38
topo_manhattan          0.11    0.86    140        0.89   48   1.95
topo_rockies            0.08    0.58    115        0.71   37   2.27
topo_scan_1984          0.13    1.83    250        1.00   31   2.87
topo_wetlands           0.05    0.23     83        0.40   35   0.73
vaccination_sites       0.33    1.88    340       87.51  157   1.31
```

geology_michie differs because Poppler shows a photo whose parent layer is
switched off. With all layers on (`CORPETI_ALL_LAYERS=1`) the US Topo maps,
photo included, take 0.35-0.41 s.
