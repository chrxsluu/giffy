# giffy

2026-11-02 · Christopher Luu

Fast, full-quality GIFs from a handful of photos, made for [shimmy](https://github.com/chrxsluu/shimmy), the four-lens wigglecam. giffy turns the lens photos into a wiggle GIF that keeps their full size. Out of the box it lines the frames up on one point and evens out the lenses' lighting. It also makes plain GIFs.

giffy is written in Rust. Use it from Python, from the command line, or as a Rust library. On an M2 Pro it makes a 1080 px wiggle GIF from four 5 MP photos in about 27 ms, where plain Pillow takes about 900 ms (see [Results](#results)).

To try it without installing anything, open [inagiffy.app](https://inagiffy.app), a free GIF maker that runs giffy in your browser. Your photos stay on your device.

## Modes

| Mode | Plays | Lined up and evened out |
|---|---|---|
| `normal` | once, in order (1-2-3-4) | no |
| `loop` | back and forth (1-2-3-4-3-2), forever | no |
| `shimmy` (default) | back and forth, forever | yes, on the centre |

Options you pass yourself win over the mode's choices: `order=` sets the playback, `align=` lines up any mode, and `align=None` turns alignment off.

## Install

Releases come with ready-made packages for Linux (x86-64 and ARM, so Raspberry Pi OS too) and Macs with Apple silicon:

```bash
pip install --no-index --find-links https://github.com/chrxsluu/giffy/releases/expanded_assets/v0.3.0 giffy
```

Keep the `--no-index`: giffy isn't on PyPI, so a `giffy` that shows up there one day would be someone else's.

On other machines, or to pin giffy in a project, install from the source. That needs [Rust](https://rustup.rs):

```bash
uv add "giffy @ git+https://github.com/chrxsluu/giffy@v0.3.0"     # or: pip install "giffy @ git+https://github.com/chrxsluu/giffy@v0.3.0"
```

Pin a release tag, as above. Every release gets a new MAJOR.MINOR.PATCH version and a `vX.Y.Z` tag (see [CHANGELOG.md](CHANGELOG.md) for what each number means), so moving the pin to a newer tag is enough for `pip install` to pick it up. Pinning a bare commit doesn't work that way: pip keeps whatever giffy it already has with the same version number.

giffy needs Python 3.11+ and nothing else. It reads JPEG and PNG files itself. Install Pillow (9.4+) if you want to pass Pillow images, or files of other kinds.

If you don't use Python, each release also has a standalone `giffy` program for the same machines.

## Use it

```python
from giffy import make_gif

paths = ["lens1.jpg", "lens2.jpg", "lens3.jpg", "lens4.jpg"]
make_gif(paths, "shot.gif")                           # shimmy: full size, lined up on the centre
make_gif(paths, "share.gif", width=1080)              # the finished GIF is 1080 px wide
make_gif(paths, "cup.gif", align=(0.3, 0.6))          # hold this spot still instead
make_gif(paths, "wiggle.gif", mode="loop")            # back and forth, frames as shot
make_gif(paths, "plain.gif", mode="normal")           # an ordinary GIF that plays once
make_gif(paths, "best.gif", lossy=0)                  # best quality, bigger file
```

```bash
giffy shot.gif lens1.jpg lens2.jpg lens3.jpg lens4.jpg [--mode normal|loop|shimmy] [--width 1080]
      [--lossy 4] [--forward] [--align-at X Y [FRAME]] [--no-align] [--no-even] [--delay MS]
```

`giffy --help` lists every option. The command takes JPEG and PNG files.

`make_gif(images, out, width=None, delay_ms=100, order=None, colors=256, dither=True, lossy=4, threads=None, align=<by mode>, even=None, mode="shimmy")` takes paths or PIL images and returns the output path. `encode(...)` takes the same arguments and returns the GIF as bytes.

What it handles for you:
- **Rotation:** photos come out the right way up, using the camera's EXIF orientation.
- **Alpha** is dropped.
- **Exact colours:** shots with 256 colours or fewer are stored exactly.
- **Mismatched sizes:** if the photos come out different sizes, it raises `ValueError` instead of guessing. So does a `width` that would enlarge a GIF past 50 MP.
- **Oversized, forged or damaged photos:** a photo over `giffy.MAX_PIXELS` (50 MP) is rejected from its header, before anything is decoded, so a bad file can't use up memory. A file it can't read raises `OSError`.
- **Determinism:** the same photos always give the same bytes, whatever the thread count or the machine.

### Alignment

In shimmy mode, the frames are lined up so one point holds still while the scene rotates around it:

- **Which point:** the centre by default. `align=(x, y)` picks another spot, as fractions of the middle frame. `align=(x, y, frame)` takes a spot as seen in a given frame, which is what a tap on a playing GIF gives you.
- **Plain spots:** if the point is plain (sky, a blank wall) or a repeating pattern, giffy holds the nearest unique detail still instead, within 15% of the frame width.
- **No reliable match:** if nothing matches reliably, the frames stay as shot rather than lining up on a guess.
- **Crop:** the frames are cropped to the area they all share, keeping the photos' shape (4:3 on the rig). `width` is the finished width, after the crop.
- **Lighting:** each lens's brightness and colour are evened out so the wiggle doesn't flicker, without changing the shot's overall look.

For shimmy's screen, `encode_shot(...)` returns a `Shot` with the GIF and the `Alignment` it used. The alignment records the shifts, the crop, the lighting gains, a confidence score, and a status: `"aligned"`, `"moved"` (nearby detail was used) or `"none"` (frames left as shot). Make the 320 px preview first, then hand its alignment to the full GIF, so both hold exactly the same point:

```python
from giffy import encode_shot

preview = encode_shot(paths, width=320)                         # on screen first
full = encode_shot(paths, width=1080, align=preview.alignment)   # same still point and lighting
again = encode_shot(paths, width=320, align=(0.3, 0.6, 2))       # re-align on a tap seen in frame 3
```

`make_gif(paths, out, width, delay_ms)` is a drop-in for shimmy's earlier `shimmy_spike.wiggle.make_gif`.

### Rust and WebAssembly

```rust
let photos: Vec<_> = files.into_iter().map(giffy::Source::Bytes).collect(); // each a whole JPEG or PNG file
let shot = giffy::encode_shot(&photos, &giffy::Options { width: Some(1080), ..Default::default() })?;
```

`Source::File` takes a path instead, and `Source::Rgb` takes plain pixels. `giffy::VERSION` is the version you built with.

The library also builds for `wasm32-unknown-unknown`, so a web page can make GIFs on the visitor's own device, without uploading the photos. There it runs on one thread, whatever `threads` says, and gives the same bytes as everywhere else. The page needs its own JavaScript bindings, for example with `wasm-bindgen`. Run giffy in a web worker, or the page freezes until the GIF is done.

## Results

Average time over five shots of four 5 MP photos, from the JPEG files to the finished GIF, on an M2 Pro. giffy also lines the photos up and evens them out in this time, which Pillow can't do.

| GIF size | Plain Pillow | giffy 0.1.2 (C) | **giffy 0.2.0** |
|---|---|---|---|
| Full (5 MP) | 2,228 ms | 139 ms | **40 ms** |
| 1080 px | 907 ms | 70 ms | **27 ms** |
| 320 px | 321 ms | 27 ms | **14 ms** |

On 4 threads, giffy 0.2.0 takes 71, 41 and 20 ms. On an Intel N150 (4 cores, Linux), the synthetic shot takes 281 ms at full size, against 373 ms with 0.1.2.

Dark photos need a closer search, which is slower. On all cores they still take about half the time they took with 0.1.2, but at full size on one or four threads they gain nothing.

"Plain Pillow" is `frames[0].save(out, save_all=True, ...)`. It doesn't dither, so its GIFs have visible bands. It was timed once per shot and size, giffy at least nine times.

Full tables: [docs/benchmarks/rust.md](docs/benchmarks/rust.md). The older reports, [modes.md](docs/benchmarks/modes.md) and [encoder.md](docs/benchmarks/encoder.md), compare the C version with Pillow. The Raspberry Pi itself hasn't been measured yet.

## How it works

Everything happens in Rust, on every core. Photos stay in the form the JPEG stores them in (brightness, and colour at half size) until the encoder needs a row of pixels, so whole images are hardly ever copied.

1. **Decode** (`jpeg.rs`). Reading a JPEG is mostly reading its Huffman codes, one after the other. giffy starts at many places in the file at once. A start in the middle of a code goes wrong at first, falls into step after a few blocks, and the pieces are joined where they agree. Unusual JPEGs, such as progressive ones, go through [libjpeg-turbo-rs](https://crates.io/crates/libjpeg-turbo-rs).
2. **Line up, crop, even out** (shimmy mode, `align.rs`).
   - **Matching:** on a 320 px grey copy, giffy finds where the detail around the still point sits in each frame. It uses zero-mean normalised cross-correlation, so a brighter lens can't fool it.
   - **All or nothing:** every frame is aligned, or none is. One weak lens is filled in from its evenly spaced neighbours.
   - **Finish:** the shifts are refined at full resolution, the frames are cropped to their shared area, and each lens gets per-channel gains that multiply to 1.
3. **One palette for the whole shot** (`core.rs`). Exact colours if there are 256 or fewer. Otherwise Wu's variance split on a 5-bit histogram of about 1M sampled pixels, then three k-means passes.
4. **Dither and compress, many strips at a time** (`encoder.rs`). With Floyd–Steinberg dithering and LZW, each pixel waits for the one before it, which leaves a core idle most of the time. So each frame is cut into up to 32 strips, and every core works on 8 or 16 of them in step, with SIMD (NEON, or AVX2 where the chip has it). The strips join into one normal GIF image: each starts with a cleared LZW table, which GIF allows anywhere.
5. **Lossy LZW, with the error diffused.** Each pixel may take any of the 4 nearest colours that are at most `lossy` or so further away than the nearest, if that continues the current LZW string. The extra error goes to its neighbours like any dither error, so areas keep their true colour.
6. **Crowded palettes get a closer look** (`crowded.rs`). In dark or very smooth photos, dozens of colours would do for a pixel. There, and for enlarged photos, small palettes and `dither=False`, giffy compares every possible continuation. That is slower but keeps the files small.
7. **Each unique frame is encoded once.** The back-and-forth loop writes frames 2 and 3 twice from the same bytes, under one global colour table.

## Tests

```bash
uv run pytest      # the package, through Python
cargo test         # the parts Python can't see, and photos from memory
```

GIFs are read by three independent decoders that must agree: Pillow, ffmpeg (when installed) and a plain-Python reference (`tests/refdec.py`).

What they cover:
- **The encoder:** sizes from 1×1 to 25 MP, exact small palettes, lossy colour fidelity, no seams between strips, bad arguments and randomised shots.
- **Reading photos:** every common kind of JPEG and PNG comes out as Pillow decodes it, all eight EXIF orientations, resizing, and 400 damaged JPEGs that must not crash it.
- **Alignment:** generated shots with known shifts, covering foreground vs background, taps on other frames, plain spots, flat and dark shots, repeating patterns, a weak lens and taps at the frame edge.
- **Lighting:** known lens colour differences are removed without changing the overall look.
- **The same bytes everywhere:** the exact bytes of four GIFs are pinned for every machine, and the NEON and AVX2 code must match the portable version.

GitHub Actions runs all of it on every pull request, on Linux (x86-64 and ARM) and macOS. It also runs the Rust tests and the `giffy` command as WebAssembly in Node (`tests/wasi.mjs`), and compares those GIFs with the native ones.

## Layout

```text
src/pipeline.rs         options, and the steps from photos to GIF
src/jpeg.rs             the parallel JPEG decoder
src/image.rs, frame.rs  opening photos, resizing, rows of pixels
src/align.rs            finding the still point, the shared crop, lighting gains
src/core.rs             palette, exact LZW, patch matching
src/encoder.rs, avx2.rs dither + lossy LZW, many strips at a time
src/crowded.rs          the closer search for crowded palettes
src/cli.rs, main.rs     the giffy command
src/python.rs           the module behind the Python package
python/giffy/           the Python package: make_gif, encode, encode_shot
tests/                  pytest suite, Rust library tests, the reference decoder
bench/                  benchmarks (bring your own photo sets)
docs/                   design, plans and benchmark reports
tools/check_release.py  what the release button checks before it publishes
CHANGELOG.md            what changed in each version
```

## Releasing

1. On a branch, set `version` in `pyproject.toml` and `Cargo.toml`, run `uv lock` and `cargo check`, and change the version in the install commands above.
2. In [CHANGELOG.md](CHANGELOG.md), rename `## [Unreleased]` to `## [x.y.z] - date`, or add that section if there isn't one. It has one line per change, each starting with its type (`feat:`, `bugfix:`, `perf:`, `deps:`, `docs:`, `chore:` or `security:`). At the bottom of the file, add a link for the new version and make the `[Unreleased]` link start from it.
3. Merge that to `main`, then on GitHub open **Actions**, pick **release** and click **Run workflow** on `main`. It runs the tests, builds the packages and programs, tags that commit `vx.y.z` and publishes the release with the changelog section as its notes. It stops before testing if the version isn't newer than the last release, a lock file or the install commands have another version, or the changelog section is missing or has a line without a type (`tools/check_release.py`).

Dependabot checks the Python packages, the Rust crates and the GitHub Actions once a week and opens a pull request for updates. Merge one only when its tests pass, and note it in the changelog as a `deps:` line.

## License

All rights reserved, for now.
