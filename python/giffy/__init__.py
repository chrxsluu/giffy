"""giffy: fast wiggle GIFs that keep the photos' full size and quality.

    from giffy import make_gif
    make_gif(["lens1.jpg", "lens2.jpg", "lens3.jpg", "lens4.jpg"], "shot.gif")

Three modes: "normal" plays the photos once, in order, like any GIF; "loop"
plays them 1-2-3-4-3-2 forever; "shimmy" (the default) is loop with the frames
lined up on one point and evened out.

All the work happens in Rust. Pillow is only needed for photos given as Pillow
images, and for files other than JPEG and PNG.
"""
from __future__ import annotations

import math
import os
import sys
from dataclasses import astuple, dataclass, replace
from pathlib import Path
from typing import TYPE_CHECKING, Iterable, Sequence, Union

from . import _giffy
from ._giffy import MAX_PIXELS

if TYPE_CHECKING:
    from PIL import Image

__all__ = ["Alignment", "CENTER", "MODES", "Shot", "encode", "encode_shot", "make_gif", "wiggle_order"]

Source = Union[str, os.PathLike, "Image.Image"]
LOSSY = 4
CENTER = (0.5, 0.5)
MODES = ("normal", "loop", "shimmy")
ALIGN_BY_MODE = object()


@dataclass(frozen=True)
class Alignment:
    ref: int                                  # reference frame: (n - 1) // 2
    point: tuple[float, float]                # still point in the ref frame, fractions (after any move to nearby detail)
    shifts: tuple[tuple[float, float], ...]   # per frame: where the point sits minus where it sits in ref, fractions of w, h
    crop: tuple[float, float, float, float]   # left, top, right, bottom in ref-frame fractions; (0, 0, 1, 1) = no crop
    aspect: float                             # w / h of the frames it was made for
    status: str                               # "aligned" | "moved" (nearby detail used) | "none"
    confidence: float                         # worst frame's best score; 0.0 when status is "none"
    gains: tuple[tuple[float, float, float], ...] = ()   # per-frame lighting gains; () = no evening


@dataclass(frozen=True)
class Shot:
    gif: bytes
    alignment: Alignment | None   # None when alignment was off


def wiggle_order(n: int) -> list[int]:
    """Back-and-forth playback: 4 frames -> 1-2-3-4-3-2 (0-based)."""
    return list(range(n)) + list(range(n - 2, 0, -1))


def _pixels(im: Image.Image) -> tuple[int, int, bytes, int]:
    if not 0 < im.width * im.height <= MAX_PIXELS:
        raise ValueError(f"photo is {im.width}x{im.height} pixels; allowed 1..{MAX_PIXELS} in all")
    orientation = im.getexif().get(0x0112, 1)
    rgb = im if im.mode == "RGB" else im.convert("RGB")
    return rgb.width, rgb.height, rgb.tobytes(), orientation if orientation in range(1, 9) else 1


def _photo(src: Source):
    if isinstance(src, bytes):
        src = os.fsdecode(src)
    if isinstance(src, (str, os.PathLike)):
        try:
            with open(src, "rb") as f:
                start = f.read(4)
        except OSError:
            return src  # Rust reports it, after checking the options
        if start.startswith(b"\xff\xd8") or start == b"\x89PNG":
            return src
    elif not hasattr(src, "read"):
        return _pixels(src)
    try:
        from PIL import Image
    except ImportError:
        raise OSError(f"{src} is not a JPEG or PNG file; install Pillow to use other kinds") from None
    with Image.open(src) as im:
        return _pixels(im)


def _align_for_rust(align):
    if align is None:
        return None
    if align is ALIGN_BY_MODE:
        return "mode"
    if isinstance(align, Alignment):
        # one that has been through JSON holds lists
        return astuple(replace(align, point=tuple(align.point), shifts=[tuple(s) for s in align.shifts]))
    point = tuple(align)
    if len(point) not in (2, 3):
        raise ValueError(f"align {point} must be (x, y) or (x, y, frame)")
    return point if len(point) == 3 else (*point, None)


def encode(images: Sequence[Source], width: int | None = None, delay_ms: float = 100,
           order: Iterable[int] | None = None, colors: int = 256, dither: bool = True,
           lossy: float = LOSSY, threads: int | None = None, align=ALIGN_BY_MODE, even: bool | None = None,
           mode: str = "shimmy") -> bytes:
    """GIF bytes for `images`: encode_shot(...).gif."""
    return encode_shot(images, width, delay_ms, order, colors, dither, lossy, threads, align, even, mode).gif


def encode_shot(images: Sequence[Source], width: int | None = None, delay_ms: float = 100,
                order: Iterable[int] | None = None, colors: int = 256, dither: bool = True,
                lossy: float = LOSSY, threads: int | None = None, align=ALIGN_BY_MODE, even: bool | None = None,
                mode: str = "shimmy") -> Shot:
    """The GIF for `images` (paths or PIL images), and how it was aligned.

    mode: "normal" plays once, in order; "loop" plays 1-2-3-4-3-2 forever;
    "shimmy" is loop plus alignment on the centre. Options passed explicitly
    (order, align, even) override what the mode would pick.
    width: None keeps the photos' size; else the finished GIF is this many px wide.
    order: playback order as frame indexes; None = the mode's (1-2-3-4, or 1-2-3-4-3-2).
    lossy: to make the file smaller, a pixel may take a palette colour about this
    much further (RGB distance) from its dithered target colour than the nearest
    one is; 0 = best quality. Shots with <= `colors` colours are always stored exactly.
    threads: None = one per core. It never changes the GIF.
    align: the point to hold still, (x, y) as fractions of the middle frame or
    (x, y, frame) for a point seen in another frame; an Alignment from an
    earlier call (e.g. the preview) to reuse; or None to leave frames as shot.
    Default: the centre in shimmy mode, frames as shot otherwise.
    even: even out brightness and colour between the lenses. None (default) = when
    aligning; frames left as shot may not show the same view, so evening them is
    only done when asked for with even=True.
    Alpha is dropped. All photos must come out the same size.
    """
    if isinstance(lossy, bool) or not isinstance(lossy, (int, float)) or not math.isfinite(lossy) or lossy < 0:
        raise ValueError(f"lossy must be a finite number >= 0, got {lossy!r}")
    if width is not None and not 1 <= width <= 0xFFFF:
        raise ValueError(f"width must be 1..65535, got {width}")
    order = None if order is None else list(order)
    unused = (0, 0, b"", 1)
    photos = [_photo(src) if order is None or i in order else unused for i, src in enumerate(images)]
    gif, alignment = _giffy.encode(photos, width, delay_ms, order, colors, bool(dither), lossy, threads,
                                   _align_for_rust(align), None if even is None else bool(even), mode)
    if alignment is not None:
        ref, point, shifts, crop, aspect, status, confidence, gains = alignment
        alignment = Alignment(ref, point, tuple(shifts), tuple(crop), aspect, status, confidence, tuple(map(tuple, gains)))
    return Shot(gif, alignment)


def make_gif(images: Sequence[Source], out: str | os.PathLike, width: int | None = None,
             delay_ms: float = 100, **kw) -> Path:
    """Write encode(images, ...) to `out` and return its path."""
    out = Path(out)
    out.write_bytes(encode(images, width, delay_ms, **kw))
    return out


def main(argv: Sequence[str] | None = None) -> None:
    """The `giffy` command. Exits with 2 on bad options and 1 when the GIF can't be made."""
    if code := _giffy.main(list(sys.argv[1:] if argv is None else argv)):
        sys.exit(code)
