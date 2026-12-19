# How far from the hardware's limits

The claim to prove: speed is limited by the processor, not by our code. A
case counts as proven when its time is within about 1.5x of a floor worked out
from measured hardware speeds. **As of 2026-12-19 that holds for one case.**

## Measured on this machine (Zen 5, 4 cores at 5.09 and 6 at 3.32 GHz)

| What | Speed |
|---|---|
| New memory, first touch | 764 ns per 4 KB page (5.4 GB/s) |
| Write / copy / read, one core | 59 / 23.4 / 46.7 GB/s |
| Write / copy / read, all cores | 75 / 34.4 / 75-77 GB/s |
| AES-256 decryption, one core | 7.8 GB/s |
| 512-bit arithmetic, all cores | 6.8x one core at 10 threads, 8.5x at 20 |

## Cases

| Case | Time | Floor | Ratio | State |
|---|---|---|---|---|
| enigma | 1.26 s | 0.93 s | 1.35 | proven for this method, see below |
| all others | | not worked out | | open |

**enigma**: 10^5 rounds for 10^6 pixels. A round is 5 operations, 3 of which
need the multiplier, and a core does one such 512-bit operation per cycle: 3
cycles for 8 pixels. 10^5 x 10^6 / 8 x 3 = 3.75 x 10^10 cycles, at 40.3 GHz
over all cores: 0.93 s. In single precision, with the remainder taken less
often, the floor itself might be about half.

## Known not to be at the limit

- **cebolla** (2.3 s, 24 CPU-s): each clip is worked out again in every band.
- **gigapixel** (2.0 s): uses all cores throughout; no floor worked out yet.
- **abismo** (0.7 s): one thread interprets; the others wait for it.
- **babel p2**: 20 threads are no faster than one.
- **geology_fraser** (0.9 s), **plan_mislata** (0.5 s): thousands of small
  images, read mostly by one thread.
- **Memory on maps**: 80-580 MB, where Poppler takes 30-160 MB.

## Real maps, 2000 pixels, against Poppler

    bench/maps.py get; bench/maps.py ref; bench/maps.py

```
                      ours s   CPU s     MB   poppler s   MB   mean difference
geology_arkansas        0.75    3.33    322        5.76   55   2.85
geology_deathvalley     0.60    2.79    576        3.25   53   3.16
geology_fraser          0.92    4.39    268        5.94   41   2.11
geology_michie          0.20    0.41    149        2.38   60   66.13
icemap                  0.04    0.14     78        0.17   35   4.32
park_north_manitou      0.08    0.93    170        0.56   30   1.77
park_valley_forge       0.53    1.22    578        0.89   67   1.72
plan_mislata            0.53    0.61    122        1.31   31   1.36
scan_ankara_1924        0.27    0.45    242        0.77   39   5.62
topo_canyon             0.14    0.60    138        0.82   37   3.38
topo_manhattan          0.19    0.80    146        0.89   48   1.95
topo_rockies            0.12    0.50    133        0.71   37   2.27
topo_scan_1984          0.13    1.79    216        1.00   31   2.87
topo_wetlands           0.08    0.25    117        0.40   35   0.73
vaccination_sites       0.70    1.71    281       87.51  157   1.30
```

geology_michie differs because Poppler shows a photo whose parent layer is
switched off. With all layers on (`CORPETI_ALL_LAYERS=1`) the US Topo maps,
photo included, take 0.4-0.6 s.
