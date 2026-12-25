"""Pictures to test with, and ways to look at the GIFs made from them."""
import random
import shutil
import struct
import subprocess

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageStat

import refdec

FFMPEG = shutil.which("ffmpeg")


def scene(w=640, h=480, n=4, shift=6, seed=7):
    """Photos of blurred blobs on a gradient, each a little further along, with noise."""
    rnd = random.Random(seed)
    big = Image.new("RGB", (w + shift * n, h))
    d = ImageDraw.Draw(big)
    for y in range(h):
        t = y / h
        d.line([(0, y), (big.width, y)], fill=(int(120 + 100 * t), int(170 - 40 * t), int(230 - 160 * t)))
    for _ in range(80):
        x, y, r = rnd.randrange(big.width), rnd.randrange(h), rnd.randrange(5, 60)
        d.ellipse([x - r, y - r, x + r, y + r], fill=tuple(rnd.randrange(256) for _ in range(3)))
    big = big.filter(ImageFilter.GaussianBlur(2))
    out = []
    for i in range(n):
        noise = Image.effect_noise((w, h), 12).convert("RGB")
        out.append(ImageChops.add(big.crop((i * shift, 0, i * shift + w, h)), noise, scale=1.0, offset=-128))
    return out


def unrepeating_texture(w=320, h=240, seed=1) -> Image.Image:
    rnd = random.Random(seed)
    im = Image.new("L", (w, h), 128)
    d = ImageDraw.Draw(im)
    for _ in range(w * h // 300):
        x, y, r = rnd.randrange(w), rnd.randrange(h), rnd.randrange(3, 14)
        d.ellipse([x - r, y - r, x + r, y + r], fill=rnd.randrange(256))
    return im.filter(ImageFilter.GaussianBlur(1.5))


def textured_rgb(w, h, seed=1) -> Image.Image:
    return Image.merge("RGB", [unrepeating_texture(w, h, seed + k) for k in range(3)])


def shifted(im: Image.Image, dx: int, dy: int) -> Image.Image:
    out = Image.new(im.mode, im.size, 128)
    out.paste(im, (dx, dy))
    return out


def parallax(n, fg_shift, bg_shift, size=(640, 480), seed=3, disc=True, shake=None):
    """A textured disc in front of a textured wall, which move `fg_shift` and `bg_shift` px per photo."""
    w, h = size
    ref, m = (n - 1) // 2, abs(bg_shift) * n + 8
    v = max([abs(s) for s in shake or [0]]) + 1
    bg = textured_rgb(w + 2 * m, h + 2 * v, seed)
    fg = textured_rgb(w, h, seed + 10)
    r = round(0.15 * w)
    frames = []
    for i in range(n):
        sy = v - (shake[i] if shake else 0)
        f = bg.crop((m - bg_shift * (i - ref), sy, m - bg_shift * (i - ref) + w, sy + h))
        if disc:
            cx, cy = w // 2 + fg_shift * (i - ref), h // 2 + (shake[i] if shake else 0)
            mask = Image.new("L", (w, h))
            ImageDraw.Draw(mask).ellipse([cx - r, cy - r, cx + r, cy + r], fill=255)
            f.paste(shifted(fg, fg_shift * (i - ref), shake[i] if shake else 0), (0, 0), mask)
        frames.append(f)
    return frames


def save_all(tmp_path, ims, ext="jpg", **kw):
    paths = []
    for i, im in enumerate(ims):
        paths.append(tmp_path / f"lens{i + 1}.{ext}")
        im.save(paths[-1], **kw)
    return paths


def pillow_rgb(path) -> list[bytes]:
    with Image.open(path) as im:
        out = []
        for i in range(im.n_frames):
            im.seek(i)
            out.append(im.convert("RGB").tobytes())
        return out


def ffmpeg_rgb(path) -> list[bytes]:
    with open(path, "rb") as f:
        w, h = struct.unpack("<HH", f.read(10)[6:10])
    # ffmpeg repeats frames to hold a frame rate unless told to pass them through
    raw = subprocess.run([FFMPEG, "-v", "error", "-i", str(path), "-fps_mode", "passthrough",
                          "-f", "rawvideo", "-pix_fmt", "rgb24", "-"],
                         check=True, capture_output=True).stdout
    return [raw[i:i + w * h * 3] for i in range(0, len(raw), w * h * 3)]


def decode(gif: bytes, tmp_path, slow_decoder=True) -> list[Image.Image]:
    """The GIF's frames, once every decoder at hand agrees on them."""
    p = tmp_path / "decoded.gif"
    p.write_bytes(gif)
    frames = pillow_rgb(p)
    if FFMPEG:
        assert ffmpeg_rgb(p) == frames
    if slow_decoder:
        pal = gif[13:13 + 3 * (2 << (gif[10] & 7))]
        colours = [pal[i:i + 3] for i in range(0, len(pal), 3)]
        assert [b"".join(map(colours.__getitem__, idx)) for idx in refdec.decode(gif)] == frames
    size = struct.unpack("<HH", gif[6:10])
    return [Image.frombytes("RGB", size, f) for f in frames]


def channel_means(im: Image.Image, box=None) -> list[float]:
    return ImageStat.Stat(im if box is None else im.crop(box)).mean


def drift(frames: list[Image.Image], at=(0.5, 0.5), reach=6) -> int:
    """How many px the detail at a point moves between the first frame and any other."""
    w, h = frames[0].size
    p = max(16, w // 10)
    x = min(max(round(at[0] * w - p / 2), reach), w - p - reach)
    y = min(max(round(at[1] * h - p / 2), reach), h - p - reach)
    patch = frames[0].crop((x, y, x + p, y + p))

    def miss(f, dx, dy):
        return sum(ImageStat.Stat(ImageChops.difference(patch, f.crop((x + dx, y + dy, x + dx + p, y + dy + p)))).mean)

    offsets = [(dx, dy) for dx in range(-reach, reach + 1) for dy in range(-reach, reach + 1)]
    return max(max(map(abs, min(offsets, key=lambda d: miss(f, *d)))) for f in frames[1:])
