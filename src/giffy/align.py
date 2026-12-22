from __future__ import annotations

import math
from dataclasses import dataclass

from PIL import Image, ImageStat

from . import _giffy

ANALYSIS_WIDTH = 320
PATCH_SIDE_FRAC = 0.10
SEARCH_X_FRAC_PER_LENS = 0.12
SEARCH_Y_FRAC = 0.06
MATCH_SCORE_MIN = 0.85
MATCH_LEAD_MIN = 0.08
DETAIL_STDDEV_MIN = 5.0
SELF_MATCH_SECOND_PEAK_MAX = 0.90
NEAREST_DETAIL_FRAC_MAX = 0.15
REFINE_PATCH_MAX_PX = 128

CENTER = (0.5, 0.5)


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


class _AnalysisLuma:
    def __init__(self, im: Image.Image):
        self.im = im
        self.w, self.h = im.size
        self.buf = im.tobytes()


def analysis_copy(frame: Image.Image) -> Image.Image:
    w, h = frame.size
    aw = min(ANALYSIS_WIDTH, w)
    ah = max(1, round(h * aw / w))
    if (aw, ah) == (w, h):
        return frame
    whole_shrink = min(w // aw, h // ah)
    f = frame.reduce(whole_shrink) if whole_shrink > 1 else frame
    return f.resize((aw, ah), Image.Resampling.BOX)


def _analysis(frames: list[Image.Image], smalls=None) -> list[_AnalysisLuma]:
    return [_AnalysisLuma(s.convert("L")) for s in (smalls or [analysis_copy(f) for f in frames])]


def _patch_corner_near(lum: _AnalysisLuma, cx: float, cy: float, p: int) -> tuple[int, int]:
    x = min(max(round(cx - p / 2), 0), lum.w - p)
    y = min(max(round(cy - p / 2), 0), lum.h - p)
    return x, y


def _match(a: _AnalysisLuma, b: _AnalysisLuma, x: int, y: int, p: int, rx: int, ry: int):
    return _giffy.match(a.buf, b.buf, a.w, a.h, x, y, p, 0, 0, rx, ry)


def _has_unique_detail(lum: _AnalysisLuma, x: int, y: int, p: int, rx: int, ry: int) -> bool:
    if ImageStat.Stat(lum.im.crop((x, y, x + p, y + p))).stddev[0] < DETAIL_STDDEV_MIN:
        return False
    return _match(lum, lum, x, y, p, rx, ry)[3] <= SELF_MATCH_SECOND_PEAK_MAX


def _nearest_detail(lum: _AnalysisLuma, cx: float, cy: float, p: int, rx: int, ry: int):
    x, y = _patch_corner_near(lum, cx, cy, p)
    if _has_unique_detail(lum, x, y, p, rx, ry):
        return x, y, False
    k, limit = 1, NEAREST_DETAIL_FRAC_MAX * lum.w
    while k * p / 2 <= limit:
        r = k * p / 2
        m = max(8, round(2 * math.pi * r / (p / 2)))
        for j in range(m):
            a = 2 * math.pi * j / m
            x, y = _patch_corner_near(lum, cx + r * math.sin(a), cy - r * math.cos(a), p)
            if _has_unique_detail(lum, x, y, p, rx, ry):
                return x, y, True
        k += 1
    return None


def _none(n: int, ref: int, aspect: float, point=CENTER) -> Alignment:
    return Alignment(ref, (float(point[0]), float(point[1])), ((0.0, 0.0),) * n, (0.0, 0.0, 1.0, 1.0), aspect,
                     "none", 0.0)


def _is_reliable(match) -> bool:
    _, _, score, runner_up, borders_off_frame = match
    return score >= MATCH_SCORE_MIN and score - runner_up >= MATCH_LEAD_MIN and not borders_off_frame


def _shift_from_evenly_spaced_neighbours(shifts: dict[int, tuple[int, int]], lens: int, ref: int):
    steps = [i - ref for i in shifts if i != ref]
    fit = []
    for axis in (0, 1):
        seen = [shifts[i][axis] for i in shifts if i != ref]
        per_step = sum(a * b for a, b in zip(seen, steps)) / sum(a * a for a in steps)
        if any(abs(v - per_step * s) > max(2, 0.25 * abs(per_step)) for v, s in zip(seen, steps)):
            return None
        fit.append(per_step)
    return tuple(round(f * (lens - ref)) for f in fit)


def find(frames: list[Image.Image], at: tuple = CENTER, smalls: list[Image.Image] | None = None) -> Alignment:
    n = len(frames)
    ref = (n - 1) // 2
    w, h = frames[0].size
    aspect = w / h
    if n < 2:
        return _none(n, ref, aspect)
    lum = _analysis(frames, smalls)
    aw, ah = lum[0].w, lum[0].h
    p = round(PATCH_SIDE_FRAC * ANALYSIS_WIDTH)
    if min(aw, ah) < 2 * p:
        return _none(n, ref, aspect)
    src = at[2] if len(at) > 2 else ref
    if not 0 <= src < n:
        raise ValueError(f"frame {src} is not in this shot")
    ry = max(1, round(SEARCH_Y_FRAC * ah))

    def rx(lens_steps: int) -> int:
        return max(1, round(SEARCH_X_FRAC_PER_LENS * aw * lens_steps))

    hit = _nearest_detail(lum[src], at[0] * aw, at[1] * ah, p, rx(1), ry)
    if hit is None:
        return _none(n, ref, aspect, at[:2])
    x, y, moved = hit
    if src != ref:
        m = _match(lum[src], lum[ref], x, y, p, rx(abs(src - ref)), ry)
        if not _is_reliable(m):
            return _none(n, ref, aspect, at[:2])
        x, y = _patch_corner_near(lum[ref], x + m[0] + p / 2, y + m[1] + p / 2, p)

    shifts, scores, bad = {ref: (0, 0)}, [], []
    for i in range(n):
        if i == ref:
            continue
        m = _match(lum[ref], lum[i], x, y, p, rx(abs(i - ref)), ry)
        if _is_reliable(m):
            shifts[i] = (m[0], m[1])
            scores.append(m[2])
        else:
            bad.append(i)
    if bad:
        filled = _shift_from_evenly_spaced_neighbours(shifts, bad[0], ref) if len(bad) == 1 and n >= 3 else None
        if filled is None:
            return _none(n, ref, aspect, at[:2])
        shifts[bad[0]] = filled

    px = [shifts[i] for i in range(n)]
    l, t, r, b = crop_boxes((aw, ah), px)[ref]
    return Alignment(ref, ((x + p / 2) / aw, (y + p / 2) / ah), tuple((dx / aw, dy / ah) for dx, dy in px),
                     (l / aw, t / ah, r / aw, b / ah), aspect, "moved" if moved else "aligned", min(scores))


def _match_near(a: Image.Image, b: Image.Image, x: int, y: int, p: int, dx0: int, dy0: int, r: int, k: int):
    w, h = a.size
    ml = min(x // k, math.ceil((x - (x + min(0, dx0) - (r + 1) * k)) / k))
    mt = min(y // k, math.ceil((y - (y + min(0, dy0) - (r + 1) * k)) / k))
    grid_left, grid_top = x - ml * k, y - mt * k
    right = min(w, x + max(0, dx0) + (r + 1) * k + p)
    bottom = min(h, y + max(0, dy0) + (r + 1) * k + p)
    right, bottom = grid_left + (right - grid_left) // k * k, grid_top + (bottom - grid_top) // k * k
    pk = p // k
    if pk < 2 or (right - grid_left) // k < ml + pk or (bottom - grid_top) // k < mt + pk:
        return None
    box = (grid_left, grid_top, right, bottom)
    ra, rb = a.crop(box).convert("L"), b.crop(box).convert("L")
    if k > 1:
        ra, rb = ra.reduce(k), rb.reduce(k)
    m = _giffy.match(ra.tobytes(), rb.tobytes(), ra.width, ra.height, ml, mt, pk,
                     round(dx0 / k), round(dy0 / k), r, r)
    if m[2] < MATCH_SCORE_MIN or m[4]:
        return None
    return m[0] * k, m[1] * k


def refine(frames: list[Image.Image], al: Alignment) -> list[tuple[int, int]]:
    n = len(frames)
    if al.status == "none":
        return [(0, 0)] * n
    w, h = frames[0].size
    aw = min(ANALYSIS_WIDTH, w)
    p = min(w, h, max(2, round(round(PATCH_SIDE_FRAC * ANALYSIS_WIDTH) * w / aw)))
    x = min(max(round(al.point[0] * w - p / 2), 0), w - p)
    y = min(max(round(al.point[1] * h - p / 2), 0), h - p)
    k = max(1, math.ceil(p / REFINE_PATCH_MAX_PX))
    analysis_pixel = math.ceil(w / aw)
    r = analysis_pixel + 1
    steps = [(k, math.ceil(r / k) + 1), (1, k + 1)] if k > 1 else [(1, r)]
    out = []
    for i in range(n):
        d = (round(al.shifts[i][0] * w), round(al.shifts[i][1] * h))
        if i != al.ref:
            for kk, rr in steps:
                m = _match_near(frames[al.ref], frames[i], x, y, p, d[0], d[1], rr, kk)
                if m is None:
                    break
                d = m
        out.append((0, 0) if i == al.ref else d)
    return out


def crop_boxes(size: tuple[int, int], shifts_px: list[tuple[int, int]]) -> list[tuple[int, int, int, int]]:
    w, h = size
    left = max(0, max(-sx for sx, _ in shifts_px))
    right = min(w, min(w - sx for sx, _ in shifts_px))
    top = max(0, max(-sy for _, sy in shifts_px))
    bottom = min(h, min(h - sy for _, sy in shifts_px))
    sw, sh = right - left, bottom - top
    if sw < 1 or sh < 1:
        raise ValueError("the frames don't overlap")
    if sw * h > sh * w:
        cw, ch = sh * w // h, sh
    else:
        cw, ch = sw, sw * h // w
    cl, ct = left + (sw - cw) // 2, top + (sh - ch) // 2
    return [(cl + sx, ct + sy, cl + sx + cw, ct + sy + ch) for sx, sy in shifts_px]
