use crate::core::{Match, Search, match_patch};
use crate::image::{Filter, Image};
use std::f64::consts::PI;

const ANALYSIS_WIDTH: usize = 320;
const PATCH_SIDE_FRAC: f64 = 0.10;
const SEARCH_X_FRAC_PER_LENS: f64 = 0.12;
const SEARCH_Y_FRAC: f64 = 0.06;
const MATCH_SCORE_MIN: f64 = 0.85;
const MATCH_LEAD_MIN: f64 = 0.08;
const DETAIL_STDDEV_MIN: f64 = 5.0;
const SELF_MATCH_SECOND_PEAK_MAX: f64 = 0.90;
const NEAREST_DETAIL_FRAC_MAX: f64 = 0.15;
const REFINE_PATCH_MAX_PX: f64 = 128.0;
const GAIN_MIN: f64 = 0.85;
const GAIN_MAX: f64 = 1.18;
const MEASURE_WIDTH: usize = 40;

type Rgb = Image<3>;
type Luma = Image<1>;

/// Python's round(): halves go to the even number.
pub fn round(v: f64) -> i64 {
    v.round_ties_even() as i64
}

pub fn scaled_height(w: usize, h: usize, to: usize) -> usize {
    round((h * to) as f64 / w as f64).max(1) as usize
}

pub struct Alignment {
    pub reference: usize,
    pub point: (f64, f64),
    pub shifts: Vec<(f64, f64)>,
}

pub fn analysis_copy(f: &Rgb) -> Rgb {
    let aw = ANALYSIS_WIDTH.min(f.w);
    let ah = scaled_height(f.w, f.h, aw);
    let shrink = (f.w / aw).min(f.h / ah);
    if shrink > 1 { f.reduce(shrink).resize(aw, ah, Filter::Box) } else { f.resize(aw, ah, Filter::Box) }
}

fn corner_near(l: &Luma, cx: f64, cy: f64, p: usize) -> (usize, usize) {
    let half = p as f64 / 2.0;
    let near = |c: f64, side: usize| round(c - half).max(0).min((side - p) as i64) as usize;
    (near(cx, l.w), near(cy, l.h))
}

fn match_centred(a: &Luma, b: &Luma, (x, y): (usize, usize), size: usize, rx: usize, ry: usize) -> Match {
    match_patch(&a.data, &b.data, a.w, a.h, &Search { x, y, size, dx0: 0, dy0: 0, rx, ry })
}

fn has_unique_detail(l: &Luma, (x, y): (usize, usize), p: usize, rx: usize, ry: usize) -> bool {
    let (mut sum, mut sum2) = (0u64, 0u64);
    for row in l.data.chunks_exact(l.w).skip(y).take(p) {
        for &v in &row[x..x + p] {
            sum += v as u64;
            sum2 += v as u64 * v as u64;
        }
    }
    let n = (p * p) as f64;
    let stddev = ((sum2 as f64 - (sum as f64).powi(2) / n) / n).sqrt();
    stddev >= DETAIL_STDDEV_MIN && match_centred(l, l, (x, y), p, rx, ry).second <= SELF_MATCH_SECOND_PEAK_MAX
}

fn nearest_detail(l: &Luma, cx: f64, cy: f64, p: usize, rx: usize, ry: usize) -> Option<(usize, usize)> {
    let at = corner_near(l, cx, cy, p);
    if has_unique_detail(l, at, p, rx, ry) {
        return Some(at);
    }
    let half = p as f64 / 2.0;
    let mut k = 1.0;
    while k * p as f64 / 2.0 <= NEAREST_DETAIL_FRAC_MAX * l.w as f64 {
        let r = k * p as f64 / 2.0;
        let m = round(2.0 * PI * r / half).max(8);
        for j in 0..m {
            let a = 2.0 * PI * j as f64 / m as f64;
            let at = corner_near(l, cx + r * a.sin(), cy - r * a.cos(), p);
            if has_unique_detail(l, at, p, rx, ry) {
                return Some(at);
            }
        }
        k += 1.0;
    }
    None
}

fn from_evenly_spaced_neighbours(shifts: &[Option<(i64, i64)>], lens: usize, reference: usize) -> Option<(i64, i64)> {
    let step = |i: usize| i as f64 - reference as f64;
    let seen: Vec<_> = shifts.iter().enumerate().filter(|(i, _)| *i != reference).filter_map(|(i, s)| Some((step(i), (*s)?))).collect();
    let fit = |axis: fn((i64, i64)) -> i64| {
        let per_step = seen.iter().map(|&(st, s)| axis(s) as f64 * st).sum::<f64>() / seen.iter().map(|(st, _)| st * st).sum::<f64>();
        let off = seen.iter().any(|&(st, s)| (axis(s) as f64 - per_step * st).abs() > (0.25 * per_step.abs()).max(2.0));
        (!off).then(|| round(per_step * step(lens)))
    };
    Some((fit(|s| s.0)?, fit(|s| s.1)?))
}

/// Lines the frames up on the centre; None when nothing matches well enough.
pub fn find(smalls: &[Rgb]) -> Option<Alignment> {
    let n = smalls.len();
    let reference = n.checked_sub(1)? / 2;
    let lum: Vec<Luma> = smalls.iter().map(Image::luma).collect();
    let (aw, ah) = (lum[0].w, lum[0].h);
    let p = round(PATCH_SIDE_FRAC * ANALYSIS_WIDTH as f64) as usize;
    if n < 2 || aw.min(ah) < 2 * p {
        return None;
    }
    let ry = round(SEARCH_Y_FRAC * ah as f64).max(1) as usize;
    let rx = |steps: usize| round(SEARCH_X_FRAC_PER_LENS * aw as f64 * steps as f64).max(1) as usize;
    let at = nearest_detail(&lum[reference], 0.5 * aw as f64, 0.5 * ah as f64, p, rx(1), ry)?;
    let mut shifts = vec![None; n];
    shifts[reference] = Some((0, 0));
    for i in (0..n).filter(|&i| i != reference) {
        let m = match_centred(&lum[reference], &lum[i], at, p, rx(i.abs_diff(reference)), ry);
        if m.best >= MATCH_SCORE_MIN && m.best - m.second >= MATCH_LEAD_MIN && !m.edge {
            shifts[i] = Some((m.dx, m.dy));
        }
    }
    let bad: Vec<usize> = (0..n).filter(|&i| shifts[i].is_none()).collect();
    match bad[..] {
        [] => {}
        [i] if n >= 3 => shifts[i] = Some(from_evenly_spaced_neighbours(&shifts, i, reference)?),
        _ => return None,
    }
    let half = p as f64 / 2.0;
    let (fw, fh) = (aw as f64, ah as f64);
    Some(Alignment {
        reference,
        point: ((at.0 as f64 + half) / fw, (at.1 as f64 + half) / fh),
        shifts: shifts.into_iter().flatten().map(|(dx, dy)| (dx as f64 / fw, dy as f64 / fh)).collect(),
    })
}

fn match_near(a: &Rgb, b: &Rgb, (x, y): (i64, i64), p: i64, (dx0, dy0): (i64, i64), r: i64, k: i64) -> Option<(i64, i64)> {
    let before = |at: i64, d: i64| (at / k).min(((r + 1) * k - d.min(0) + k - 1) / k);
    let (ml, mt) = (before(x, dx0), before(y, dy0));
    let (left, top) = (x - ml * k, y - mt * k);
    let past = |at: i64, d: i64, start: i64, side: usize| ((side as i64).min(at + d.max(0) + (r + 1) * k + p) - start) / k;
    let (cols, rows) = (past(x, dx0, left, a.w), past(y, dy0, top, a.h));
    let size = p / k;
    if size < 2 || cols < ml + size || rows < mt + size {
        return None;
    }
    let area = [left, top, left + cols * k, top + rows * k].map(|v| v as usize);
    let shrunk = |f: &Rgb| {
        let l = f.crop(area).luma();
        if k > 1 { l.reduce(k as usize) } else { l }
    };
    let (ra, rb) = (shrunk(a), shrunk(b));
    let s = Search {
        x: ml as usize,
        y: mt as usize,
        size: size as usize,
        dx0: round(dx0 as f64 / k as f64),
        dy0: round(dy0 as f64 / k as f64),
        rx: r as usize,
        ry: r as usize,
    };
    let m = match_patch(&ra.data, &rb.data, ra.w, ra.h, &s);
    (m.best >= MATCH_SCORE_MIN && !m.edge).then_some((m.dx * k, m.dy * k))
}

/// The shifts in full-size pixels.
pub fn refine(frames: &[Rgb], al: &Alignment) -> Vec<(i64, i64)> {
    let (w, h) = (frames[0].w, frames[0].h);
    let aw = ANALYSIS_WIDTH.min(w);
    let patch = round(PATCH_SIDE_FRAC * ANALYSIS_WIDTH as f64) as f64;
    let p = round(patch * w as f64 / aw as f64).max(2).min(w.min(h) as i64);
    let corner = |c: f64, side: usize| round(c * side as f64 - p as f64 / 2.0).max(0).min(side as i64 - p);
    let at = (corner(al.point.0, w), corner(al.point.1, h));
    let k = (p as f64 / REFINE_PATCH_MAX_PX).ceil().max(1.0) as i64;
    let r = w.div_ceil(aw) as i64 + 1;
    let steps = if k > 1 { vec![(k, r.unsigned_abs().div_ceil(k as u64) as i64 + 1), (1, k + 1)] } else { vec![(1, r)] };
    let fine = |i: usize| {
        if i == al.reference {
            return (0, 0);
        }
        let mut d = (round(al.shifts[i].0 * w as f64), round(al.shifts[i].1 * h as f64));
        for &(k, r) in &steps {
            match match_near(&frames[al.reference], &frames[i], at, p, d, r, k) {
                Some(m) => d = m,
                None => break,
            }
        }
        d
    };
    (0..frames.len()).map(fine).collect()
}

/// Each frame's part of the shared area, in the frames' own shape. None when they don't overlap.
pub fn crop_boxes(w: usize, h: usize, shifts: &[(i64, i64)]) -> Option<Vec<[usize; 4]>> {
    let (w, h) = (w as i64, h as i64);
    let span = |side: i64, d: fn(&(i64, i64)) -> i64| {
        let start = shifts.iter().map(|s| -d(s)).max().unwrap_or(0).max(0);
        let end = shifts.iter().map(|s| side - d(s)).min().unwrap_or(side).min(side);
        (start, end - start)
    };
    let ((left, sw), (top, sh)) = (span(w, |s| s.0), span(h, |s| s.1));
    if sw < 1 || sh < 1 {
        return None;
    }
    let (cw, ch) = if sw * h > sh * w { (sh * w / h, sh) } else { (sw, sw * h / w) };
    let (l, t) = (left + (sw - cw) / 2, top + (sh - ch) / 2);
    Some(shifts.iter().map(|(dx, dy)| [l + dx, t + dy, l + dx + cw, t + dy + ch].map(|v| v as usize)).collect())
}

pub fn gains(frames: &[Rgb]) -> Vec<[f64; 3]> {
    let to = MEASURE_WIDTH.min(frames[0].w);
    let size = scaled_height(frames[0].w, frames[0].h, to);
    let small: Vec<Rgb> = frames.iter().map(|f| f.resize(to, size, Filter::Box)).collect();
    let n = frames.len();
    let mut out = vec![[1.0; 3]; n];
    for c in 0..3 {
        let mut ratios = vec![Vec::new(); n];
        for i in 0..to * size {
            let px = || small.iter().map(|s| s.data[3 * i + c] as u32);
            if px().any(|v| !(16..=240).contains(&v)) {
                continue;
            }
            let mean = px().sum::<u32>() as f64 / n as f64;
            for (r, v) in ratios.iter_mut().zip(px()) {
                r.push(mean / v as f64);
            }
        }
        if ratios[0].is_empty() {
            continue;
        }
        let g: Vec<f64> = ratios.iter_mut().map(|r| median(r)).collect();
        let geometric_mean = (g.iter().map(|v| v.ln()).sum::<f64>() / n as f64).exp();
        for (o, g) in out.iter_mut().zip(g) {
            o[c] = (g / geometric_mean).clamp(GAIN_MIN, GAIN_MAX);
        }
    }
    out
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    let mid = v.len() / 2;
    if v.len() % 2 == 1 { v[mid] } else { (v[mid - 1] + v[mid]) / 2.0 }
}

pub fn apply_gains(f: &mut Rgb, g: [f64; 3]) {
    if g == [1.0; 3] {
        return;
    }
    let lut = g.map(|k| std::array::from_fn::<u8, 256, _>(|v| round(v as f64 * k).min(255) as u8));
    for px in f.data.as_chunks_mut::<3>().0 {
        *px = std::array::from_fn(|c| lut[c][px[c] as usize]);
    }
}
