import json
import random
from dataclasses import asdict, replace

import pytest
from PIL import Image, ImageDraw

from giffy import Alignment, Shot, encode, encode_shot, make_gif
from scenes import channel_means, decode, drift, parallax, save_all, shifted, textured_rgb

FG = [(-20, 0), (0, 0), (20, 0), (40, 0)]
FULL_SEARCH_PX = 2  # alignment works at 320 px, so its shifts are this coarse on a 640 px photo


def shifts_px(al: Alignment, size=(640, 480)) -> list[tuple[int, int]]:
    return [(round(dx * size[0]), round(dy * size[1])) for dx, dy in al.shifts]


def near(got, want, tol=FULL_SEARCH_PX):
    return all(abs(a - c) <= tol and abs(b - d) <= tol for (a, b), (c, d) in zip(got, want)) and len(got) == len(want)


def frames_of(gif: bytes, tmp_path):
    return decode(gif, tmp_path, slow_decoder=False)


def still_point(al: Alignment) -> tuple[float, float]:
    """The held point, in the finished GIF."""
    l, t, r, b = al.crop
    return (al.point[0] - l) / (r - l), (al.point[1] - t) / (b - t)


def holds_still(shot: Shot, tmp_path) -> bool:
    return drift(frames_of(shot.gif, tmp_path), still_point(shot.alignment)) <= 1


def test_center_holds_the_foreground(tmp_path):
    frames = parallax(4, 20, 4)
    shot = encode_shot(frames)
    assert shot.alignment.status == "aligned" and shot.alignment.ref == 1
    assert near(shifts_px(shot.alignment), FG)
    assert holds_still(shot, tmp_path)
    as_shot = frames_of(encode(frames, align=None, even=False), tmp_path)
    assert drift(as_shot) > 1 and as_shot[0].size == (640, 480)


def test_tap_on_background_holds_the_background(tmp_path):
    shot = encode_shot(parallax(4, 20, 4), align=(0.1, 0.1))
    assert shot.alignment.status in ("aligned", "moved")
    assert near(shifts_px(shot.alignment), [(4 * (i - 1), 0) for i in range(4)])
    assert holds_still(shot, tmp_path)


def test_tap_on_another_frame(tmp_path):
    shot = encode_shot(parallax(4, 20, 4), align=((320 + 40) / 640, 0.5, 3))
    assert shot.alignment.status == "aligned" and near(shifts_px(shot.alignment), FG)
    assert holds_still(shot, tmp_path)


def test_tap_counts_frames_as_given_not_as_played():
    frames = parallax(4, 20, 4)
    played = [1, 2, 3]
    al = encode_shot(frames, order=played, align=[0.5625, 0.5, 3]).alignment
    assert al == encode_shot(frames[1:], align=(0.5625, 0.5, 2)).alignment
    with pytest.raises(ValueError, match="isn't played"):
        encode(frames, order=played, align=(0.5, 0.5, 0))


def test_plain_center_moves_to_nearby_detail(tmp_path):
    frames = parallax(4, 0, 6, disc=False)
    for f in frames:
        ImageDraw.Draw(f).rectangle([288, 208, 352, 272], fill=(120, 120, 120))
    shot = encode_shot(frames)
    al = shot.alignment
    assert al.status == "moved"
    assert 0 < abs(al.point[0] - 0.5) + abs(al.point[1] - 0.5) and abs(al.point[0] - 0.5) <= 0.15
    assert near(shifts_px(al), [(6 * (i - 1), 0) for i in range(4)])
    assert holds_still(shot, tmp_path)


def noise(size=(640, 480), seed=9):
    return Image.frombytes("RGB", size, random.Random(seed).randbytes(size[0] * size[1] * 3))


def stripes():
    im = Image.new("L", (680, 480))
    im.putdata([255 if (x // 6) % 2 else 0 for y in range(480) for x in range(680)])
    return [im.crop((8 * i, 0, 8 * i + 640, 480)).convert("RGB") for i in range(4)]


@pytest.mark.parametrize("frames", [
    pytest.param(lambda: [Image.new("RGB", (640, 480), (128, 128, 128))] * 4, id="flat"),
    pytest.param(lambda: [noise(seed=i).point(lambda v: v % 6) for i in range(4)], id="dark noise"),
    pytest.param(stripes, id="repeating pattern"),
    pytest.param(lambda: parallax(4, 20, 4, shake=[68, 0, -68, 34]), id="too much shake"),
    pytest.param(lambda: parallax(4, 20, 4)[:2] + [noise(seed=1), noise(seed=2)], id="two bad lenses"),
    pytest.param(lambda: [textured_rgb(40, 30, s) for s in range(4)], id="tiny"),
    pytest.param(lambda: [textured_rgb(200, 150)], id="single"),
])
def test_no_reliable_match_leaves_the_frames_as_shot(tmp_path, frames):
    frames = frames()
    shot = encode_shot(frames)
    al, n = shot.alignment, len(frames)
    assert al.status == "none" and al.confidence == 0.0
    assert al.shifts == ((0.0, 0.0),) * n and al.crop == (0.0, 0.0, 1.0, 1.0) and al.gains == ((1.0, 1.0, 1.0),) * n
    assert frames_of(shot.gif, tmp_path)[0].size == frames[0].size


@pytest.mark.parametrize("bad_lens", [noise, lambda: textured_rgb(640, 480, 77)])
def test_one_weak_lens_is_filled_in(bad_lens):
    frames = parallax(4, 20, 4)
    frames[3] = bad_lens()
    al = encode_shot(frames).alignment
    assert al.status == "aligned" and near(shifts_px(al), FG)


def test_hand_shake_up_and_down(tmp_path):
    shake = [20, 0, -18, 10]
    shot = encode_shot(parallax(4, 20, 4, shake=shake))
    assert shot.alignment.status == "aligned"
    assert near(shifts_px(shot.alignment), [(dx, sy) for (dx, _), sy in zip(FG, shake)])
    assert holds_still(shot, tmp_path)


def test_same_decisions_at_any_size():
    frames = parallax(4, 20, 4)
    big = [f.resize((1280, 960), Image.Resampling.LANCZOS) for f in frames]
    a, b = (encode_shot(f, 320).alignment for f in (frames, big))
    assert a.status == b.status
    assert abs(a.point[0] - b.point[0]) <= 1 / 320 and abs(a.point[1] - b.point[1]) <= 1 / 240
    assert all(abs(p - q) <= 1 / 320 for s, t in zip(a.shifts, b.shifts) for p, q in zip(s, t))


def test_the_crop_is_shared_and_keeps_the_shape(tmp_path):
    shot = encode_shot(parallax(4, 20, 4))
    w, h = frames_of(shot.gif, tmp_path)[0].size
    assert abs(w * 3 - h * 4) <= 4 and w < 640
    l, t, r, b = shot.alignment.crop
    assert all(l + dx >= -0.004 and r + dx <= 1.004 and t + dy >= -0.004 and b + dy <= 1.004 for dx, dy in shot.alignment.shifts)
    assert abs((r - l) * 640 - w) <= 4


def test_alignment_records_what_happened():
    al = encode_shot(parallax(4, 20, 4), even=False).alignment
    assert al.aspect == pytest.approx(640 / 480) and 0.85 <= al.confidence <= 1.0 and al.gains == ()


def scaled(im: Image.Image, k: tuple[float, float, float]) -> Image.Image:
    return Image.merge("RGB", [b.point([min(255, round(v * f)) for v in range(256)]) for b, f in zip(im.split(), k)])


def channel_mean_spread(frames, box=None) -> float:
    ms = [channel_means(f, box) for f in frames]
    return max((max(m[c] for m in ms) - min(m[c] for m in ms)) / (sum(m[c] for m in ms) / len(ms)) for c in range(3))


def evened(frames, tmp_path):
    return frames_of(encode(frames, align=None, even=True, mode="normal"), tmp_path)


def test_even_removes_lens_differences(tmp_path):
    base = textured_rgb(320, 240, 5)
    frames = [base, scaled(base, (1.08, 0.95, 1.0)), base, scaled(base, (0.93, 1.04, 1.06))]
    assert channel_mean_spread(frames) > 0.05
    assert channel_mean_spread(evened(frames, tmp_path)) < 0.01


def test_even_measures_past_clipped_pixels(tmp_path):
    base = textured_rgb(320, 240, 5)
    ImageDraw.Draw(base).rectangle([0, 0, 223, 239], fill=(255, 255, 255))
    frames = [base, scaled(base, (1.05, 1.05, 1.05)), base, base]
    mid = (224, 0, 320, 240)
    assert channel_mean_spread(frames, mid) > 0.03
    assert channel_mean_spread(evened(frames, tmp_path), mid) < 0.01


def test_even_leaves_matching_lenses_alone():
    same = encode_shot([textured_rgb(320, 240, 5)] * 4).alignment
    assert same.status == "aligned" and all(abs(v - 1.0) < 1e-6 for g in same.gains for v in g)
    moving = encode_shot(parallax(4, 20, 4)).alignment
    assert all(abs(v - 1.0) <= 0.01 for g in moving.gains for v in g)


def test_even_is_capped():
    base = textured_rgb(320, 240, 5)
    al = encode_shot([base, scaled(base, (0.5, 0.5, 0.5)), base, base]).alignment
    assert al.status == "aligned" and max(al.gains[1]) == 1.18 and all(0.85 <= v for g in al.gains for v in g)


def test_no_align_means_no_evening_unless_asked():
    frames = [textured_rgb(640, 480, s) for s in (1, 20, 40, 60)]
    assert encode(frames, align=None) == encode(frames, align=None, even=False)
    assert encode(frames, align=None, even=True) != encode(frames, align=None, even=False)


def test_width_is_the_final_width(tmp_path):
    w, h = frames_of(encode(parallax(4, 20, 4), width=320), tmp_path)[0].size
    assert w == 320 and abs(h - 240) <= 1


def test_preview_and_full_hold_the_same_point(tmp_path):
    frames = parallax(4, 20, 4)
    preview = encode_shot(frames, width=160)
    full = encode_shot(frames, width=640, align=preview.alignment)
    assert preview.alignment == full.alignment
    assert holds_still(preview, tmp_path) and holds_still(full, tmp_path)


def test_an_alignment_survives_json():
    frames = parallax(4, 20, 4)
    preview = encode_shot(frames, width=160)
    stored = Alignment(**json.loads(json.dumps(asdict(preview.alignment))))
    assert encode(frames, align=stored) == encode(frames, align=preview.alignment)


def test_reused_alignment_must_fit():
    al = encode_shot(parallax(4, 20, 4)).alignment
    with pytest.raises(ValueError, match="different shot"):
        encode_shot(parallax(3, 20, 4), align=al)
    with pytest.raises(ValueError, match="different shot"):
        encode_shot(parallax(4, 20, 4, size=(640, 360)), align=al)
    for broken in (dict(gains=al.gains[:2]), dict(shifts=((1e300, 0.0),) * 4), dict(status="odd")):
        with pytest.raises(ValueError):
            encode_shot(parallax(4, 20, 4), align=replace(al, **broken))


def test_far_subject_no_crop(tmp_path):
    assert frames_of(encode(parallax(4, 0, 0)), tmp_path)[0].size == (640, 480)


@pytest.mark.parametrize("ext,kw", [("jpg", dict(quality=95)), ("jpg", dict(quality=95, progressive=True)), ("png", {})])
def test_every_kind_of_file_lines_up_the_same(tmp_path, ext, kw):
    frames = parallax(4, 40, 8, size=(2600, 1960))
    from_files, from_pixels = (encode_shot(f, 640).alignment for f in (save_all(tmp_path, frames, ext, **kw), frames))
    assert from_files.status == from_pixels.status == "aligned"
    assert near(shifts_px(from_files), shifts_px(from_pixels))


@pytest.mark.parametrize("as_files", [(0,), (1, 3), (2, 3), (3,)])
def test_files_and_pillow_images_mix(tmp_path, as_files):
    frames = parallax(4, 40, 8, size=(2600, 1960))
    paths = save_all(tmp_path, frames, quality=95)
    shot = encode_shot([paths[i] if i in as_files else f for i, f in enumerate(frames)], width=320)
    assert shot.alignment.status == "aligned" and holds_still(shot, tmp_path)


def test_holds_still_at_full_size(tmp_path):
    w, h = 2592, 1944
    square = textured_rgb(420, 420, 31)
    frames = []
    for i in range(4):
        f = Image.new("RGB", (w, h), (128, 128, 128))
        f.paste(square, (w // 2 + 180 + 30 * (i - 1), h // 2 - 210))
        frames.append(f)
    shot = encode_shot(frames)
    assert shot.alignment.status == "moved" and holds_still(shot, tmp_path)


@pytest.mark.parametrize("corner", [(0.0, 0.0), (0.99, 0.01), (1.0, 1.0), (-3.0, 9.0)])
def test_tap_in_a_corner_is_right_or_unaligned(corner):
    al = encode_shot(parallax(4, 20, 4), align=corner).alignment
    assert al.status == "none" or near(shifts_px(al), [(4 * (i - 1), 0) for i in range(4)]), al


def test_make_gif_from_files(tmp_path):
    paths = save_all(tmp_path, parallax(4, 20, 4, size=(800, 600)), quality=92)
    out = make_gif(paths, tmp_path / "w.gif", 640, 100)
    assert out == tmp_path / "w.gif"
    frames = decode(out.read_bytes(), tmp_path)
    assert len(frames) == 6 and frames[0].width == 640


def test_shifted_photos_line_up_to_the_pixel(tmp_path):
    base = textured_rgb(900, 700, 4)
    offsets = [(-13, 5), (0, 0), (17, -4), (31, 9)]
    shot = encode_shot([shifted(base, dx, dy).crop((60, 40, 860, 640)) for dx, dy in offsets], lossy=0)
    frames = frames_of(shot.gif, tmp_path)
    assert drift(frames, still_point(shot.alignment)) == 0
