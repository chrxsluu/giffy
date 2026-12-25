# giffy 0.2.0 (Rust) vs 0.1.2 (C)

2026-12-25 · Christopher Luu

The same photos through both versions, in shimmy mode at default settings, from the JPEG files to a finished GIF on disk. Both run in Python unless noted. Each number is the average over the shots of the median time per shot (9 runs, 3 for one thread), on an M2 Pro (8 fast and 4 slow cores). Runs disturbed by other programs were repeated.

## Daylight photos

Five shots of four 5 MP photos: four from a Fuji camera and one synthetic.

| GIF size | 0.1.2, its 4 threads | 0.2.0, all cores | 0.2.0, 4 threads | 0.1.2, 1 thread | 0.2.0, 1 thread |
|---|---|---|---|---|---|
| Full | 139 ms | **40 ms** (3.4×) | 71 ms | 471 ms | 254 ms |
| 1080 px | 70 ms | **27 ms** (2.6×) | 41 ms | 235 ms | 139 ms |
| 320 px | 27 ms | **14 ms** (1.9×) | 20 ms | 81 ms | 66 ms |

0.1.2 can't use more than one thread per photo.

## Dark photos

Two night shots. Their colours are too close together for the fast encoder, so giffy uses its closer search.

| GIF size | 0.1.2, its 4 threads | 0.2.0, all cores | 0.2.0, 4 threads | 0.1.2, 1 thread | 0.2.0, 1 thread |
|---|---|---|---|---|---|
| Full | 122 ms | **58 ms** (2.1×) | 124 ms | 409 ms | 458 ms |
| 1080 px | 95 ms | **41 ms** (2.3×) | 73 ms | 325 ms | 264 ms |
| 320 px | 22 ms | **13 ms** (1.6×) | 20 ms | 62 ms | 67 ms |

At full size, dark photos gain nothing on four threads and are 12% slower than before on one.

## From the command line

A fresh start for every GIF, daylight photos.

| GIF size | 0.1.2 | 0.2.0 from pip | 0.2.0 standalone program |
|---|---|---|---|
| Full | 229 ms | 77 ms | 54 ms |
| 1080 px | 117 ms | 59 ms | 35 ms |
| 320 px | 71 ms | 46 ms | 22 ms |

## Plain Pillow

The same daylight photos through `frames[0].save(out, save_all=True, ...)`, playing 1-2-3-4-3-2, after decoding and resizing with Pillow. One run per shot and size, averaged over the five shots. Pillow doesn't line the photos up or dither.

| GIF size | Plain Pillow |
|---|---|
| Full | 2,228 ms |
| 1080 px | 907 ms |
| 320 px | 321 ms |

## Slower hardware

An Intel N150 (4 cores, Linux, 0.1.2 built with gcc), synthetic shot.

| GIF size | 0.1.2, 4 threads | 0.2.0, 4 threads | 0.1.2, 1 thread | 0.2.0, 1 thread |
|---|---|---|---|---|
| Full | 373 ms | **281 ms** | 925 ms | 610 ms |
| 1080 px | 143 ms | **115 ms** | 385 ms | 303 ms |
| 320 px | 64 ms | **47 ms** | 154 ms | 157 ms |

No Raspberry Pi has been measured yet.

## File size and quality

- **File size:** on average the same. Single shots came out between 9% smaller and 3% bigger. The worst cases found were 6% bigger for small, heavily compressed photos being enlarged, and 9% bigger for a computer-made gradient with no noise in it.
- **Quality:** within about 0.25 dB of 0.1.2 (PSNR, plain and blurred) at full size, which isn't visible. Resized GIFs come out slightly closer to the uncompressed original than before (0.1 to 0.7 dB, blurred): most JPEGs store colour at half size, and 0.2.0 resizes that once instead of twice.

The Fuji photos aren't in the repo. `uv run python bench/bench.py` compares giffy with Pillow on the synthetic shot, or on your own.
