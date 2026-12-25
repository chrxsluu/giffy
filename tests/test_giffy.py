import hashlib
import io
import math
import random
import struct
import subprocess
import sys

import pytest
from PIL import Image, ImageChops, ImageFilter, ImageOps, ImageStat

import giffy
from giffy import encode, encode_shot, make_gif, wiggle_order
from scenes import decode, save_all, scene

OFF = dict(align=None, even=False)


def psnr(a: Image.Image, b: Image.Image) -> float:
    mse = sum(ImageStat.Stat(ImageChops.difference(a, b)).sum2) / (a.width * a.height * 3)
    return 10 * math.log10(255 ** 2 / mse) if mse else math.inf


def distinct_colours(n: int) -> list[tuple[int, int, int]]:
    return [(i, (i * 37) % 256, 255 - i) for i in range(n)]


def picture(indexes, w, h, colours) -> Image.Image:
    im = Image.new("RGB", (w, h))
    im.putdata([colours[i] for i in indexes])
    return im


@pytest.mark.parametrize("w,h,colours,kind", [
    (1, 1, 4, "random"), (2, 1, 4, "random"), (7, 3, 8, "random"), (255, 1, 256, "random"), (256, 1, 256, "random"),
    (300, 200, 256, "random"), (300, 200, 2, "random"), (513, 77, 32, "random"), (640, 480, 256, "zeros"),
    (640, 480, 256, "ramp"), (640, 480, 16, "mostly-zero"), (1, 5000, 256, "zeros")])
def test_few_colours_are_stored_exactly(tmp_path, w, h, colours, kind):
    rnd, n = random.Random(w * 1000 + h + colours), w * h
    indexes = {"zeros": lambda: [0] * n, "ramp": lambda: [i % colours for i in range(n)],
               "mostly-zero": lambda: [rnd.choice([rnd.randrange(colours), 0, 0, 0]) for _ in range(n)],
               "random": lambda: rnd.choices(range(colours), k=n)}[kind]()
    im = picture(indexes, w, h, distinct_colours(colours))
    frames = decode(encode([im, im], mode="normal"), tmp_path)
    assert [f.tobytes() for f in frames] == [im.tobytes()] * 2


def test_the_colour_table_is_no_bigger_than_needed():
    im = picture([0, 1, 2, 3, 4], 5, 1, distinct_colours(5))
    assert encode([im], **OFF)[10] & 7 == 2  # GIF colour tables hold 2**(n + 1) colours


def test_a_very_long_exact_picture(tmp_path):
    im = Image.frombytes("L", (5000, 5000), random.Random(5).randbytes(25_000_000)).convert("RGB")
    assert decode(encode([im], mode="normal"), tmp_path, slow_decoder=False)[0].tobytes() == im.tobytes()


def test_257_colours_are_not_exact(tmp_path):
    colours = [(i, 255 - i, (i * 7) % 256) for i in range(256)] + [(255, 255, 255)]
    im = picture(range(257), 257, 1, colours)
    assert decode(encode([im], **OFF), tmp_path)[0].tobytes() != im.tobytes()


@pytest.mark.parametrize("lossy", [2.0, 4.0, 12.0, 60.0])
def test_lossy_makes_smaller_files_and_keeps_colour(tmp_path, lossy):
    src = scene(1500, 1000, n=1)[0]
    exact, ours = (encode([src], mode="normal", lossy=v) for v in (0, lossy))
    assert len(ours) < len(exact)

    def block_errors(gif):
        (got,), a = decode(gif, tmp_path, slow_decoder=lossy == 4.0), src.reduce(10)
        diff = ImageChops.difference(a, got.reduce(10)).tobytes()
        return got, sorted(max(diff[i:i + 3]) for i in range(0, len(diff), 3))

    (_, base), (got, errors) = block_errors(exact), block_errors(ours)
    assert sum(errors) / len(errors) <= sum(base) / len(base) + 0.1 + lossy / 60
    assert errors[len(errors) * 99 // 100] <= base[len(base) * 99 // 100] + 1 + lossy / 30
    assert psnr(got, src) > (30 if lossy <= 12 else 22)


def test_flat_areas_stay_small():
    w, h = 1200, 900
    across, down = Image.linear_gradient("L").rotate(90).resize((w, h)), Image.linear_gradient("L").resize((w, h))
    im = Image.merge("RGB", (across, down, Image.radial_gradient("L").resize((w, h))))
    assert len(encode([im], dither=False, mode="normal")) < 62_000


def tuned_pillow(frames):
    w, h = frames[0].size
    mos = Image.new("RGB", (256 * len(frames), round(h * 256 / w)))
    for i, f in enumerate(frames):
        mos.paste(f.resize((256, mos.height), Image.Resampling.BILINEAR), (i * 256, 0))
    pal = mos.quantize(256, method=Image.Quantize.FASTOCTREE)
    return [f.quantize(palette=pal, dither=Image.Dither.FLOYDSTEINBERG).convert("RGB") for f in frames]


@pytest.mark.parametrize("look", ["bright", "dark and smooth"])
def test_quality_at_least_tuned_pillow(tmp_path, look):
    src = scene()
    if look != "bright":
        src = [f.filter(ImageFilter.GaussianBlur(6)).point(lambda v: v // 6) for f in src]
    for lossy in (0, giffy.LOSSY):
        gif = decode(encode(src, lossy=lossy, mode="normal"), tmp_path, slow_decoder=False)
        ours = sum(map(psnr, gif, src)) / 4
        theirs = sum(map(psnr, tuned_pillow(src), src)) / 4
        assert ours >= theirs, (lossy, ours, theirs)


@pytest.mark.parametrize("spread", [200, 20])  # 20: colours so close that they need the slower search
def test_strips_leave_no_seams(tmp_path, spread):
    w, h, rnd = 900, 700, random.Random(8)
    # every row looks like every other, so a row that comes out worse stands out
    px = bytes(min(255, 20 + v + rnd.randrange(9)) for _ in range(h) for x in range(w) for v in (x * spread // w, spread // 2, spread - x * spread // w))
    src = Image.frombytes("RGB", (w, h), px)
    got, = decode(encode([src], mode="normal"), tmp_path, slow_decoder=False)
    blur = ImageFilter.GaussianBlur(1.5)
    diff = ImageChops.difference(got.filter(blur), src.filter(blur))
    rows = [sum(ImageStat.Stat(diff.crop((0, y, w, y + 1))).rms) for y in range(h)]
    assert max(rows[8:-8]) < 1.5 * sorted(rows)[h // 2]


def test_width_resizes_and_default_keeps_size(tmp_path):
    paths = save_all(tmp_path, scene(800, 600, n=2))
    with Image.open(make_gif(paths, tmp_path / "a.gif", **OFF)) as g:
        assert g.size == (800, 600) and g.n_frames == 2
    for width in (640, 200, 90, 1000):
        with Image.open(make_gif(paths, tmp_path / "b.gif", width=width, **OFF)) as g:
            assert g.size == (width, width * 3 // 4 if width % 4 == 0 else round(width * 0.75))


def test_the_height_follows_the_photo_not_its_shrunk_decode(tmp_path):
    # both decode at 1/8 or 1/2 to exactly the width asked for, but one row too tall
    for size, width, want in [((4000, 3001), 500, (500, 375)), ((1000, 1001), 500, (500, 500))]:
        photo = Image.new("RGB", size, (90, 120, 200))
        p, = save_all(tmp_path, [photo])
        assert [f.size for f in decode(encode([p, photo], width=width, mode="normal"), tmp_path)] == [want] * 2


@pytest.mark.parametrize("width", [None, 300, 1000])
@pytest.mark.parametrize("kw", [dict(subsampling=0), dict(subsampling=1), dict(subsampling=2),
                                dict(subsampling=2, restart_marker_rows=1), dict(subsampling=0, restart_marker_blocks=3)])
def test_jpegs_come_out_as_pillow_decodes_them(tmp_path, kw, width):
    src = scene(803, 601, n=1)[0]
    p, = save_all(tmp_path, [src], quality=95, **kw)
    with Image.open(p) as im:
        want = im.convert("RGB")
    if width is None:
        # the same pixels, so the very same GIF
        assert encode([p], mode="normal") == encode([want], mode="normal")
    else:
        want = want.resize((width, round(601 * width / 803)), Image.Resampling.LANCZOS)
        got, = decode(encode([p], width, mode="normal"), tmp_path, slow_decoder=False)
        assert got.size == want.size and psnr(got, want) > 30


def test_progressive_jpegs_look_like_baseline_ones(tmp_path):
    src = scene(803, 601, n=1)[0]
    baseline, = save_all(tmp_path, [src], quality=95)
    progressive = tmp_path / "p.jpg"
    src.save(progressive, quality=95, progressive=True)
    assert encode([baseline], mode="normal") == encode([progressive], mode="normal")


def test_jpegs_stored_as_rgb_keep_their_colours(tmp_path):
    src = scene(160, 120, n=1)[0]
    # Pillow stores the channels of a YCbCr image as they are, so these are really red, green and blue
    p, = save_all(tmp_path, [Image.merge("YCbCr", src.split())], quality=95, subsampling=0)
    data = bytearray(p.read_bytes())
    assert data[2:4] == b"\xff\xe0"  # the JFIF marker, which would mean YCbCr
    del data[2:4 + struct.unpack(">H", data[4:6])[0]]
    marked = data[:2] + b"\xff\xee\x00\x0eAdobe\x00\x64" + bytes(5) + data[2:]
    frame, scan = data.index(b"\xff\xc0") + 10, data.index(b"\xff\xda") + 5
    for k, name in enumerate(b"RGB"):
        data[frame + 3 * k] = data[scan + 2 * k] = name
    for name, rgb in [("marked.jpg", marked), ("by-name.jpg", data)]:
        (tmp_path / name).write_bytes(rgb)
        assert psnr(decode(encode([tmp_path / name], mode="normal"), tmp_path)[0], src) > 28, name


@pytest.mark.parametrize("ext,kw", [("jpg", dict(quality=95)), ("jpg", dict(quality=95, subsampling=1)), ("png", {})])
@pytest.mark.parametrize("orientation", range(1, 9))
def test_exif_orientation_is_applied(tmp_path, orientation, ext, kw):
    exif = Image.Exif()
    exif[0x0112] = orientation
    paths = save_all(tmp_path, scene(401, 300, n=1), ext, exif=exif, **kw)
    with Image.open(paths[0]) as im:
        want = ImageOps.exif_transpose(im).convert("RGB")
        from_pillow = encode([im], mode="normal")
    got, = decode(encode(paths, mode="normal"), tmp_path, slow_decoder=False)
    assert got.size == want.size and psnr(got, want) > 30
    assert decode(from_pillow, tmp_path, slow_decoder=False)[0].size == want.size
    small, = decode(encode(paths, width=200, mode="normal"), tmp_path, slow_decoder=False)
    want = want.resize((200, round(want.height * 200 / want.width)), Image.Resampling.LANCZOS)
    assert small.size == want.size and psnr(small, want) > 28


@pytest.mark.parametrize("mode", ["RGB", "RGBA", "L", "LA", "P", "1", "I;16"])
def test_png_kinds(tmp_path, mode):
    base = scene(64, 48, n=1)[0]
    im = Image.frombytes("I;16", (64, 48), bytes(b for v in base.convert("L").tobytes() for b in (0, v))) if mode == "I;16" else base.convert(mode)
    want = base.convert("L").convert("RGB") if mode == "I;16" else im.convert("RGB")
    p, = save_all(tmp_path, [im], "png")
    assert encode([p], mode="normal") == encode([want], mode="normal")


def test_other_files_and_pillow_modes_load(tmp_path):
    base = scene(64, 48, n=1)[0]
    for ext in ("bmp", "tiff", "webp"):
        assert decode(encode(save_all(tmp_path, [base], ext), mode="normal"), tmp_path)[0].size == (64, 48)
    for mode in ("RGBA", "L", "P", "CMYK"):
        assert decode(encode([base.convert(mode)], **OFF), tmp_path)[0].size == (64, 48)
    cmyk, = save_all(tmp_path, [base.convert("CMYK")], "jpg", quality=95)
    assert psnr(decode(encode([cmyk], mode="normal"), tmp_path)[0], base) > 25


def test_works_without_pillow(tmp_path):
    paths = save_all(tmp_path, scene(64, 48, n=2)) + save_all(tmp_path, scene(64, 48, n=1), "bmp")
    for name, data in [("empty.jpg", b""), ("text.jpg", b"not a photo")]:
        (tmp_path / name).write_bytes(data)
        paths.append(tmp_path / name)
    code = """if True:
        import sys
        sys.modules["PIL"] = None  # as if it weren't installed
        import giffy
        assert giffy.encode(sys.argv[1:3])[:6] == b"GIF89a"
        for unreadable in sys.argv[3:]:
            try:
                giffy.encode([unreadable])
            except OSError as e:
                assert "Pillow" in str(e)
            else:
                raise SystemExit(unreadable + " was accepted")
    """
    subprocess.run([sys.executable, "-c", code, *map(str, paths)], check=True)


def test_caller_images_are_not_changed():
    im = scene(64, 48, n=1)[0].convert("RGBA")
    before = im.tobytes()
    encode([im, im], width=32)
    assert im.mode == "RGBA" and im.size == (64, 48) and im.tobytes() == before


def test_files_opened_by_the_caller_and_byte_paths(tmp_path):
    p, = save_all(tmp_path, scene(64, 48, n=1), "png")
    want = encode([p], mode="normal")
    with open(p, "rb") as f:
        assert encode([f], mode="normal") == encode([io.BytesIO(p.read_bytes())], mode="normal") == want
    assert encode([bytes(p)], mode="normal") == encode([str(p)], mode="normal") == want


def test_photos_left_out_of_the_order_are_not_opened(tmp_path):
    a, b = save_all(tmp_path, scene(64, 48, n=2))
    assert encode([a, b, "/no/such.jpg"], order=[0, 1]) == encode([a, b], order=[0, 1])


def test_many_wide_frames_keep_their_colours(tmp_path):
    photos = [scene(5000, 40, n=1, seed=i)[0] for i in range(3)] * 40
    frames = decode(encode(photos, mode="normal"), tmp_path, slow_decoder=False)
    assert len(frames) == 120 and psnr(frames[1], photos[1]) > 20


def test_order_and_delay(tmp_path):
    src = scene(64, 48, n=3)
    p = tmp_path / "o.gif"
    p.write_bytes(encode(src, order=[2, 0], delay_ms=40))
    with Image.open(p) as g:
        assert g.n_frames == 2 and g.info["duration"] == 40


@pytest.mark.parametrize("kw", [dict(order=[]), dict(order=[0, 4]), dict(order=[-1]), dict(width=0), dict(width=-5),
                                dict(delay_ms=-20), dict(delay_ms=10 ** 7), dict(delay_ms=float("nan")), dict(colors=0),
                                dict(colors=300), dict(width=65536), dict(lossy=float("nan")), dict(lossy="4"),
                                dict(lossy=-1), dict(mode="boomerang"), dict(align=(0.5,)), dict(align=(0.5, float("nan"))),
                                dict(align=(0.5, 0.5, 2)), dict(align=(0.5, 0.5, -1)),
                                dict(threads=-1), dict(width=10 ** 30)])
def test_bad_arguments(kw):
    single_colour_frames = [Image.new("RGB", (32, 24))] * 2
    with pytest.raises(ValueError):
        encode(single_colour_frames, **kw)


def test_photos_that_do_not_fit_together():
    with pytest.raises(ValueError, match="differ in size"):
        encode([Image.new("RGB", (10, 10)), Image.new("RGB", (10, 11))])
    with pytest.raises(ValueError):
        encode([])
    with pytest.raises(ValueError):
        encode([Image.new("RGB", (0, 0))] * 2, mode="loop")


def test_photos_of_two_sizes_may_come_out_the_same(tmp_path):
    big, small = scene(400, 300, n=1)[0], scene(200, 150, n=1)[0]
    assert decode(encode([big, small], width=100, mode="normal"), tmp_path)[1].size == (100, 75)
    with pytest.raises(ValueError, match="differ in size"):
        encode([big, small], width=100)


def test_files_that_cannot_be_read(tmp_path):
    with pytest.raises(FileNotFoundError):
        encode([tmp_path / "missing.jpg"])
    whole = save_all(tmp_path, scene(400, 300, n=1))[0].read_bytes()
    for name, data in [("cut.jpg", whole[:5000]), ("head.jpg", whole[:200]), ("cut.png", b"\x89PNG\r\n\x1a\n" + b"\0" * 40),
                       ("text.txt", b"not a photo"), ("empty.jpg", b"")]:
        (tmp_path / name).write_bytes(data)
        with pytest.raises(OSError):
            encode([tmp_path / name])


@pytest.mark.parametrize("kw", [{}, dict(restart_marker_rows=1), dict(progressive=True)])
def test_jpegs_missing_their_last_bytes_are_refused(tmp_path, kw):
    whole = save_all(tmp_path, scene(400, 300, n=1), **kw)[0].read_bytes()
    for missing in (3, 10, 60):
        (tmp_path / "cut.jpg").write_bytes(whole[:-missing])
        with pytest.raises(OSError):
            encode([tmp_path / "cut.jpg"])


def test_a_jpeg_missing_only_its_end_marker_is_complete(tmp_path):
    whole, = save_all(tmp_path, scene(400, 300, n=1))
    (tmp_path / "cut.jpg").write_bytes(whole.read_bytes()[:-2])
    assert encode([tmp_path / "cut.jpg"]) == encode([whole])


def test_png_orientation_after_the_pixels_counts(tmp_path):
    exif = Image.Exif()
    exif[0x0112] = 6
    data = save_all(tmp_path, scene(64, 48, n=1), "png", exif=exif)[0].read_bytes()
    at = data.index(b"eXIf") - 4
    chunk = data[at:at + 12 + struct.unpack(">I", data[at:at + 4])[0]]
    end = data.index(b"IEND") - 4 - len(chunk)
    moved = data[:at] + data[at + len(chunk):]
    (tmp_path / "late.png").write_bytes(moved[:end] + chunk + moved[end:])
    assert encode([tmp_path / "late.png"]) == encode([tmp_path / "lens1.png"])


def test_damaged_jpegs_never_crash(tmp_path):
    src = scene(300, 200, n=1)[0]
    kinds = [dict(quality=90), dict(quality=70, subsampling=0), dict(quality=80, restart_marker_rows=1), dict(quality=80, progressive=True)]
    whole = []
    for kw in kinds:
        whole.append(save_all(tmp_path, [src], **kw)[0].read_bytes())
    p, made = tmp_path / "damaged.jpg", 0
    for i in range(400):
        rnd = random.Random(i)
        data = bytearray(whole[i % len(whole)])
        head = data.index(b"\xff\xda") + 14
        for _ in range(rnd.choice((1, 1, 3, 20))):
            data[rnd.randrange(2, head if rnd.random() < 0.6 else len(data))] = rnd.randrange(256)
        p.write_bytes(data[:rnd.randrange(20, len(data))] if rnd.random() < 0.15 else data)
        try:
            encode([p], width=rnd.choice((None, 60)), mode="normal")
            made += 1
        except (OSError, ValueError):
            pass
    assert 0 < made < 400


def forged_jpeg(tmp_path, w, h):
    p = tmp_path / f"forged-{w}x{h}.jpg"
    Image.new("RGB", (16, 16), (90, 120, 200)).save(p, quality=80)
    data = bytearray(p.read_bytes())
    sof = data.index(b"\xff\xc0")
    data[sof + 5:sof + 9] = struct.pack(">HH", h, w)
    p.write_bytes(bytes(data))
    return p


@pytest.mark.parametrize("mode", ["loop", "shimmy"])
def test_rejects_photos_over_the_pixel_limit_before_decoding(tmp_path, mode):
    bomb = forged_jpeg(tmp_path, 13000, 13000)
    with pytest.raises(ValueError, match="pixel"):
        encode([bomb, bomb], mode=mode)


def peak_memory_mb(photo) -> float:
    code = """if True:
        import re, resource, sys, giffy
        try:
            giffy.encode([sys.argv[1]], mode="normal")
        except (ValueError, OSError):
            pass
        if sys.platform == "darwin":
            print(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 2 ** 20)
        else:  # there, getrusage starts from the parent's peak
            print(int(re.search(r"VmHWM:\\s+(\\d+)", open("/proc/self/status").read())[1]) / 2 ** 10)
    """
    return float(subprocess.run([sys.executable, "-c", code, str(photo)], capture_output=True, text=True, check=True).stdout)


def jpeg_of_tiny_blocks(*sizes) -> bytes:
    """4 MB of blocks that take 2 bits each, for a photo of each of these sizes in turn."""
    def segment(marker, body):
        return b"\xff" + bytes([marker]) + struct.pack(">H", len(body) + 2) + body

    codes = b"\x01" + bytes(15) + b"\x00"
    frames = b"".join(segment(0xC0, struct.pack(">BHHB", 8, h, w, 3) + b"\x01\x11\x00\x02\x11\x00\x03\x11\x00") for w, h in sizes)
    return (b"\xff\xd8" + segment(0xDB, b"\x00" + b"\x01" * 64) + frames + segment(0xC4, b"\x00" + codes + b"\x10" + codes)
            + segment(0xDA, b"\x03\x01\x00\x02\x00\x03\x00\x00\x3f\x00") + bytes(4_000_000) + b"\xff\xd9")


@pytest.mark.parametrize("sizes", [[(16, 16)], [(16, 16), (30000, 30000)], [(30000, 30000), (16, 16)]])
def test_a_small_jpeg_cannot_fill_the_memory(tmp_path, sizes):
    bomb = tmp_path / "bomb.jpg"
    bomb.write_bytes(jpeg_of_tiny_blocks(*sizes))
    assert peak_memory_mb(bomb) < 150


def test_a_jpeg_without_its_quantization_table_is_refused(tmp_path):
    data = save_all(tmp_path, scene(64, 48, n=1))[0].read_bytes()
    at = data.index(b"\xff\xdb")
    (tmp_path / "no-table.jpg").write_bytes(data[:at] + data[at + 2 + struct.unpack(">H", data[at + 2:at + 4])[0]:])
    with pytest.raises(OSError):
        encode([tmp_path / "no-table.jpg"])


def test_a_thin_photo_is_not_enlarged_without_end(tmp_path):
    p, = save_all(tmp_path, [Image.new("RGB", (1, 60000), (9, 8, 7))])
    for width in (1080, 65535):
        with pytest.raises(ValueError, match="too big"):
            encode([p], width=width, mode="normal")


def run_cli(*args) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "giffy", *map(str, args)], capture_output=True, text=True)


def test_cli(tmp_path):
    paths, out = save_all(tmp_path, scene(64, 48, n=3)), tmp_path / "c.gif"
    done = run_cli(out, *paths, "--forward", "--width", 32, "--no-align", "--no-even", "--colors=16", "--no-dither",
                   "--lossy", 0, "--delay", 50, "--threads", 2)
    assert (done.returncode, done.stdout.strip()) == (0, str(out)), done.stderr
    assert out.read_bytes() == encode(paths, 32, 50, order=[0, 1, 2], colors=16, dither=False, lossy=0, **OFF)


@pytest.mark.parametrize("args,code", [((), 2), (("out.gif",), 2), (("out.gif", "a.jpg", "--mode", "boomerang"), 2),
                                       (("out.gif", "a.jpg", "--widht", "5"), 2), (("out.gif", "/no/such.jpg"), 1), (("--help",), 0)])
def test_cli_mistakes_are_explained(args, code):
    done = run_cli(*args)
    assert done.returncode == code
    assert (done.stdout if code == 0 else done.stderr).strip() and "Traceback" not in done.stderr


@pytest.mark.parametrize("colors", [2, 3, 16, 129])
def test_small_palettes(tmp_path, colors):
    for f in decode(encode(scene(200, 150, n=2), colors=colors), tmp_path):
        assert len(f.getcolors()) <= colors


def test_no_dither_keeps_each_pixel_nearer_its_colour(tmp_path):
    src = scene(200, 150, n=1)
    plain, dithered = (decode(encode(src, dither=dither, lossy=0, **OFF), tmp_path)[0] for dither in (False, True))
    assert psnr(plain, src[0]) > psnr(dithered, src[0])


def test_random_shots_decode_the_same_everywhere(tmp_path):
    rnd = random.Random(11)
    for trial in range(25):
        w, h, n = rnd.randrange(1, 300), rnd.randrange(1, 200), rnd.randrange(1, 5)
        kind = rnd.choice(["scene", "noise", "flat"])
        if kind == "scene" and w >= 16 and h >= 16:
            ims = scene(w, h, n=n, seed=trial)
        elif kind == "noise":
            ims = [Image.frombytes("RGB", (w, h), rnd.randbytes(w * h * 3)) for _ in range(n)]
        else:
            ims = [Image.new("RGB", (w, h), tuple(rnd.randrange(256) for _ in range(3))) for _ in range(n)]
        kw = dict(colors=rnd.choice([2, 7, 64, 256]), lossy=rnd.choice([0, 1.5, 4, 30]),
                  dither=rnd.random() < 0.8, order=rnd.choice([None, list(range(n))]))
        frames = decode(encode(ims, **kw), tmp_path)
        assert len(frames) == len(kw["order"] or wiggle_order(n)), (trial, kw)


def test_bytes_are_the_same_on_every_machine():
    rnd = random.Random(42)
    blobs = [[rnd.randrange(200) for _ in range(34)] for _ in range(48)]
    photos = []
    for i in range(4):
        px = bytearray()
        for y in range(300):
            for x in range(400):
                blob = blobs[(x + 6 * i) // 9][y // 9]
                px += bytes(min(255, v + rnd.randrange(12)) for v in (blob, 60 + y // 2, 220 - blob // 2))
        photos.append(Image.frombytes("RGB", (400, 300), bytes(px)))
    assert encode_shot(photos).alignment.status == "aligned"
    got = {name: hashlib.sha256(encode(photos, **kw)).hexdigest()[:16] for name, kw in {
        "loop": dict(mode="loop"), "resized": dict(mode="loop", width=230), "shimmy": {},
        "exact search": dict(mode="loop", colors=64)}.items()}
    # a change here is a change to every GIF: make it on purpose, and say so in the changelog
    assert got == {"loop": "f25336ced88c933e", "resized": "6932b35ad7477968", "shimmy": "acff927c96179946",
                   "exact search": "4ece2f48d2d4f592"}
