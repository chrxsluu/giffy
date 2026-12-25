"""The Rust rewrite against the shipped giffy: as good and as small, then how long each takes.

    (cd rust && cargo build --release)
    uv run python bench/rust.py [PHOTO_DIR ...]

Each PHOTO_DIR holds one shot's JPEGs; without any, the synthetic shot is used.
"""
import itertools
import math
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from PIL import Image, ImageFilter

import bench
import giffy

BIN = Path(__file__).parent.parent / "rust/target/release/giffy-rs"
RUNS = 9


def rust(paths, out, width=None, mode="shimmy", threads=4, runs=0):
    args = [BIN, out, *paths, "--mode", mode, "--threads", str(threads), "--bench", str(runs)]
    p = subprocess.run(args + (["--width", str(width)] if width else []), capture_output=True, text=True)
    if p.returncode:
        raise ValueError(p.stderr)
    return [float(ms) for ms in p.stdout.split()]


def frames(gif):
    with Image.open(gif) as im:
        for i in range(im.n_frames):
            im.seek(i)
            yield im.convert("RGB")


def assert_as_good(name, paths, out, **kw):
    """Blurred, the two GIFs must look alike (dither noise may differ)."""
    rust(paths, out, **kw)
    theirs = out.with_name("c.gif")
    giffy.make_gif(paths, theirs, **kw)
    ours, c = list(frames(out)), list(frames(theirs))
    assert [f.size for f in ours] == [f.size for f in c], f"{name} {kw}: frames differ in number or size"
    assert out.stat().st_size <= theirs.stat().st_size * 1.07 + 64, f"{name} {kw}: file is bigger"
    blur = ImageFilter.GaussianBlur(2)
    error = statistics.mean(bench.mse(a.filter(blur), b.filter(blur)) for a, b in zip(ours, c))
    db = 10 * math.log10(255 ** 2 / max(error, 1e-9))
    assert db > 39, f"{name} {kw}: only {db:.1f} dB alike"


def check_odd_photos(tmp):
    base = [Image.open(p).resize((901, 677)) for p in bench.synthetic()]
    few = [im.convert("L").point([v // 64 * 64 for v in range(256)]) for im in base]

    def saved(name, ims, **kw):
        paths = [tmp / f"{name}{i}.jpg" for i in range(len(ims))]
        for im, p in zip(ims, paths):
            im.save(p, **kw)
        return paths

    shots = {f"rotated{o}": saved(f"rotated{o}", base, quality=90, exif=bytes_of_orientation(o)) for o in range(1, 9)}
    shots |= {"grey": saved("grey", [im.convert("L") for im in base]), "progressive": saved("progressive", base, progressive=True),
              "full chroma": saved("chroma", base, subsampling=0), "flat": saved("flat", [Image.new("RGB", (64, 48), "red")] * 4),
              "few colours": saved("few", [im.crop((0, 0, 64, 48)) for im in few], quality=100),
              "two photos": saved("two", base[:2]), "one photo": saved("one", base[:1])}
    for (name, paths), width, mode in itertools.product(shots.items(), (None, 1200, 300), ("loop", "shimmy")):
        assert_as_good(name, paths, tmp / "odd.gif", width=width, mode=mode)
    dark = saved("dark", [Image.open(p).filter(ImageFilter.GaussianBlur(9)).point(lambda v: v // 6) for p in bench.synthetic()], quality=95)
    assert_as_good("dark and smooth", dark, tmp / "odd.gif", mode="loop")
    cut, mixed = tmp / "cut.jpg", [shots["rotated1"][0], shots["rotated6"][1]]
    cut.write_bytes(shots["rotated1"][0].read_bytes()[:20000])
    for bad in ([cut, cut], mixed, [tmp / "missing.jpg"]):
        for encode in (lambda: rust(bad, tmp / "odd.gif"), lambda: giffy.encode(bad)):
            try:
                encode()
            except (ValueError, OSError):
                continue
            raise AssertionError(f"{bad} was accepted")


def bytes_of_orientation(o):
    exif = Image.Exif()
    exif[0x0112] = o
    return exif.tobytes()


def time_both(name, paths, out):
    for width, mode, threads in itertools.product(bench.WIDTHS, ("shimmy",), sorted({1, 4, os.cpu_count()})):
        kw = {"width": width, "mode": mode, "threads": threads}
        assert_as_good(name, paths, out, **kw)
        c, r = [], []
        for _ in range(3):
            for _ in range(RUNS // 3):
                t = time.perf_counter()
                giffy.make_gif(paths, out, **kw)
                c.append((time.perf_counter() - t) * 1000)
            r += rust(paths, out, runs=RUNS // 3, **kw)
        c, r = statistics.median(c), statistics.median(r)
        print(f"{name:10} {width or 'full':>5} {mode:7} {threads}t  C {c:6.1f}  Rust {r:6.1f} ms  {c / r:.2f}x", flush=True)


if __name__ == "__main__":
    shots = {Path(d).name: sorted(Path(d).glob("*.jpg")) for d in sys.argv[1:]} or {"synthetic": bench.synthetic()}
    with tempfile.TemporaryDirectory() as d:
        check_odd_photos(Path(d))
        print("odd photos: as good")
        for name, paths in shots.items():
            time_both(name, paths, Path(d) / "out.gif")
