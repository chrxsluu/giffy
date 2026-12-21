from __future__ import annotations

import math
import statistics

from PIL import Image

GAIN_MIN, GAIN_MAX = 0.85, 1.18
MIDTONE_MIN, MIDTONE_MAX = 16, 240
MEASURE_WIDTH = 40


def gains(frames: list[Image.Image]) -> tuple[tuple[float, float, float], ...]:
    w, h = frames[0].size
    size = (min(MEASURE_WIDTH, w), max(1, round(h * min(MEASURE_WIDTH, w) / w)))
    small = [f.convert("RGB").resize(size, Image.Resampling.BOX).tobytes() for f in frames]
    n, out = len(frames), [[1.0, 1.0, 1.0] for _ in frames]
    for c in range(3):
        cols = [s[c::3] for s in small]
        ratios = [[] for _ in frames]
        for px in zip(*cols):
            if min(px) < MIDTONE_MIN or max(px) > MIDTONE_MAX:
                continue
            mean = sum(px) / n
            for i, v in enumerate(px):
                ratios[i].append(mean / v)
        if not ratios[0]:
            continue
        g = [statistics.median(r) for r in ratios]
        geometric_mean = math.exp(sum(map(math.log, g)) / n)
        for i in range(n):
            out[i][c] = min(GAIN_MAX, max(GAIN_MIN, g[i] / geometric_mean))
    return tuple(tuple(g) for g in out)


def apply(frame: Image.Image, g: tuple[float, float, float]) -> Image.Image:
    if all(v == 1.0 for v in g):
        return frame
    return frame.point([min(255, round(v * k)) for k in g for v in range(256)])
