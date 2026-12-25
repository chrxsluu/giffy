"""The Rust port against the shipped giffy: same bytes, then how long each takes.

    (cd rust && cargo build --release)
    uv run python bench/rust.py [PHOTO_DIR ...]

Each PHOTO_DIR holds one shot's JPEGs; without any, the synthetic shot is used.
"""
import itertools
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from PIL import Image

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


def assert_same(name, paths, out, **kw):
    rust(paths, out, **kw)
    assert out.read_bytes() == giffy.encode(paths, **kw), f"{name} {kw}: bytes differ"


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
    for (name, paths), width, mode in itertools.product(shots.items(), (None, 1200, 300, 100), giffy.MODES):
        assert_same(name, paths, tmp / "odd.gif", width=width, mode=mode)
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
    for width, mode, threads in itertools.product(bench.WIDTHS, ("loop", "shimmy"), (1, 4)):
        kw = {"width": width, "mode": mode, "threads": threads}
        assert_same(name, paths, out, **kw)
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
        print("odd photos: same bytes")
        for name, paths in shots.items():
            time_both(name, paths, Path(d) / "out.gif")
