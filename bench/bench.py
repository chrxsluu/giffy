"""giffy against Pillow doing the same job.

    uv run python bench/bench.py [PHOTO_DIR ...] [--threads N]

Each PHOTO_DIR holds one shot's photos (sorted by name). Without any, a synthetic
4x 2592x1944 parallax scene is made in bench/out/. Prints a Markdown table: median
time from files to GIF, file size, PSNR and blurred PSNR (sigma 1: roughly what the
eye sees through dither noise) against the photos at the GIF's size.
"""
import argparse
import math
import random
import statistics
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageOps, ImageStat

import giffy

OUT = Path(__file__).parent / "out"
RUNS = 5
WIDTHS = [None, 1080, 320]


def synthetic():
    paths = [OUT / f"lens{i + 1}.jpg" for i in range(4)]
    if all(p.exists() for p in paths):
        return paths
    W, H, SHIFT = 2592, 1944, 24  # OV5640 full size
    rnd = random.Random(7)
    big = Image.new("RGB", (W + SHIFT * 4, H))
    d = ImageDraw.Draw(big)
    for y in range(H):
        t = y / H
        c = (int(120 + 100 * t), int(170 - 40 * t), int(230 - 160 * t)) if t < 0.55 else \
            (int(60 + 40 * t), int(110 - 20 * t), int(40 + 10 * t))
        d.line([(0, y), (big.width, y)], fill=c)
    for _ in range(400):
        x, y, r = rnd.randrange(big.width), rnd.randrange(H // 3, H), rnd.randrange(15, 220)
        d.ellipse([x - r, y - r * 2, x + r, y + r], fill=tuple(rnd.randrange(256) for _ in range(3)))
    big = big.filter(ImageFilter.GaussianBlur(3))
    for i, p in enumerate(paths):
        f = big.crop((i * SHIFT, 0, i * SHIFT + W, H))
        f = ImageChops.add(f, Image.effect_noise((W, H), 18).convert("RGB"), scale=1.0, offset=-128)
        f.save(p, quality=88)
    return paths


def load(path, width):
    im = Image.open(path)
    if width:
        im.draft("RGB", (width, width))
    im = ImageOps.exif_transpose(im).convert("RGB")
    return im.resize((width, round(im.height * width / im.width)), Image.Resampling.LANCZOS) if width else im


def save(frames, out):
    seq = [frames[i] for i in giffy.wiggle_order(len(frames))]
    seq[0].save(out, save_all=True, append_images=seq[1:], duration=100, loop=0)


def plain_pillow(paths, out, width, threads):
    save([load(p, width) for p in paths], out)


def tuned_pillow(paths, out, width, threads):
    with ThreadPoolExecutor(threads) as ex:
        frames = list(ex.map(lambda p: load(p, width), paths))
        w, h = frames[0].size
        mos = Image.new("RGB", (256 * len(frames), round(h * 256 / w)))
        for i, f in enumerate(frames):
            mos.paste(f.resize((256, mos.height), Image.Resampling.BILINEAR), (i * 256, 0))
        pal = mos.quantize(256, method=Image.Quantize.FASTOCTREE)
        save(list(ex.map(lambda f: f.quantize(palette=pal, dither=Image.Dither.FLOYDSTEINBERG), frames)), out)


def psnr_and_blurred_psnr(gif, refs):
    def mse(a, b):
        return sum(ImageStat.Stat(ImageChops.difference(a, b)).sum2) / (a.width * a.height * 3)

    blur, plain, blurred = ImageFilter.GaussianBlur(1), [], []
    with Image.open(gif) as im:
        for i, ref in enumerate(refs):
            im.seek(i)
            f = im.convert("RGB")
            plain.append(mse(f, ref))
            blurred.append(mse(f.filter(blur), ref.filter(blur)))
    return [10 * math.log10(255 ** 2 / max(statistics.mean(m), 1e-9)) for m in (plain, blurred)]


def run(name, paths, threads):
    for width in WIDTHS:
        refs = [ImageOps.exif_transpose(Image.open(p)).convert("RGB") for p in paths]
        if width:
            refs = [f.resize((width, round(f.height * width / f.width)), Image.Resampling.LANCZOS) for f in refs]
        for encoder, make in [
                ("plain Pillow", plain_pillow), ("tuned Pillow", tuned_pillow),
                ("giffy, loop", lambda p, o, w, t: giffy.make_gif(p, o, w, mode="loop", threads=t)),
                ("giffy, shimmy", lambda p, o, w, t: giffy.make_gif(p, o, w, threads=t))]:
            out, times = OUT / f"{name}-{width or 'full'}-{encoder.replace(', ', '-').replace(' ', '-')}.gif", []
            for _ in range(RUNS):
                t = time.perf_counter()
                make(paths, out, width, threads)
                times.append((time.perf_counter() - t) * 1000)
            # shimmy mode crops and evens, so there's nothing to compare it with
            quality = " | " if encoder == "giffy, shimmy" else " | ".join(f"{v:.1f}" for v in psnr_and_blurred_psnr(out, refs))
            print(f"| {name} | {width or 'full'} | {encoder} | {statistics.median(times):.0f} | {out.stat().st_size / 1e6:.2f} | {quality} |", flush=True)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("shots", nargs="*", type=Path)
    ap.add_argument("--threads", type=int)
    a = ap.parse_args()
    OUT.mkdir(exist_ok=True)
    print("| Shot | Size | Encoder | ms | MB | PSNR | Blurred PSNR |\n|---|---|---|---|---|---|---|")
    for d in a.shots or [None]:
        run(d.name if d else "synthetic", sorted(p for p in d.iterdir() if p.suffix.lower() in (".jpg", ".jpeg", ".png")) if d else synthetic(), a.threads)
