import pytest
from PIL import Image

from giffy import encode, encode_shot
from scenes import decode, parallax, save_all
from test_giffy import run_cli


def gif_info(data: bytes, tmp_path):
    p = tmp_path / "m.gif"
    p.write_bytes(data)
    with Image.open(p) as im:
        return im.size, im.n_frames, im.info.get("loop"), [f.tobytes() for f in decode(data, tmp_path)]


def test_default_mode_is_shimmy():
    frames = parallax(4, 20, 4)
    assert encode(frames) == encode(frames, mode="shimmy")


def test_loop_mode_bounces_forever_unaligned(tmp_path):
    shot = encode_shot(parallax(4, 20, 4), mode="loop")
    size, n, loop, frames = gif_info(shot.gif, tmp_path)
    assert size == (640, 480) and n == 6 and loop == 0 and shot.alignment is None
    assert [frames.index(f) for f in frames] == [0, 1, 2, 3, 2, 1]
    with Image.open(tmp_path / "m.gif") as gif:
        assert gif.info["duration"] == 100


@pytest.mark.parametrize("mode", ["loop", "shimmy"])
def test_threads_never_change_the_bytes(mode):
    frames = parallax(4, 20, 4)
    one = encode(frames, mode=mode, threads=1)
    assert all(encode(frames, mode=mode, threads=n) == one for n in (3, 4, 16, None))


def test_normal_mode_plays_once_in_order(tmp_path):
    shot = encode_shot(parallax(4, 20, 4), mode="normal")
    size, n, loop, frames = gif_info(shot.gif, tmp_path)
    assert size == (640, 480) and n == 4 and loop is None and shot.alignment is None
    assert b"NETSCAPE2.0" not in shot.gif
    assert len(set(frames)) == 4


def test_normal_mode_plays_a_single_photo_once(tmp_path):
    _, n, loop, _ = gif_info(encode([parallax(1, 0, 0)[0]], mode="normal"), tmp_path)
    assert n == 1 and loop is None


def test_shimmy_mode_aligns_and_loops(tmp_path):
    shot = encode_shot(parallax(4, 20, 4), mode="shimmy")
    size, n, loop, _ = gif_info(shot.gif, tmp_path)
    assert shot.alignment.status == "aligned" and size[0] < 640 and n == 6 and loop == 0


def test_explicit_options_override_the_mode(tmp_path):
    frames = parallax(4, 20, 4)
    _, n, loop, _ = gif_info(encode(frames, mode="normal", order=[0, 1, 0]), tmp_path)
    assert n == 3 and loop is None
    shot = encode_shot(frames, mode="loop", align=(0.5, 0.5))
    assert shot.alignment.status == "aligned"
    assert encode(frames, mode="shimmy", align=None) == encode(frames, mode="loop")
    _, n, loop, _ = gif_info(encode(frames, mode="normal", align=(0.5, 0.5)), tmp_path)
    assert n == 4 and loop is None


def test_cli_modes_and_alignment(tmp_path):
    paths, out = save_all(tmp_path, parallax(4, 20, 4), "png"), tmp_path / "out.gif"
    for flags, kw in [((), {}), (("--mode", "normal"), dict(mode="normal")), (("--mode", "loop"), dict(mode="loop")),
                      (("--no-align",), dict(align=None)), (("--align-at", "0.1", "0.1"), dict(align=(0.1, 0.1))),
                      (("--align-at", "0.5625", "0.5", "3"), dict(align=(0.5625, 0.5, 3)))]:
        assert run_cli(out, *flags, *paths).returncode == 0
        assert out.read_bytes() == encode(paths, **kw), flags
