use crate::core::{Match, Search, match_patch};
use crate::image::Image;
use crate::jpeg::Plane;
use rayon::prelude::*;
use std::f64::consts::PI;

pub const ANALYSIS_WIDTH: usize = 320;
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
    (h as f64 * to as f64 / w as f64).round_ties_even().max(1.0) as usize
}

/// How a shot was lined up. Fractions are of the frames' width and height.
#[derive(Clone, Debug, PartialEq)]
pub struct Alignment {
    /// The middle frame, which the others are compared with.
    pub reference: usize,
    /// The still point in the middle frame, after any move to nearby detail.
    pub point: (f64, f64),
    /// Per frame, where the point sits minus where it sits in the middle one.
    pub shifts: Vec<(f64, f64)>,
    /// Left, top, right and bottom in the middle frame.
    pub crop: [f64; 4],
    /// Width / height of the photos it was made for.
    pub aspect: f64,
    pub status: Status,
    /// The worst frame's score; 0 when nothing was aligned.
    pub confidence: f64,
    /// Per frame, the lighting gains; empty when it wasn't evened.
    pub gains: Vec<[f64; 3]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Aligned,
    /// The point was plain, so nearby detail was used.
    Moved,
    /// Nothing matched well enough: the frames are as shot.
    None,
}

/// The point to hold still, as fractions of the middle frame or of `frame`.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    pub frame: Option<usize>,
}

impl Alignment {
    fn none(n: usize, aspect: f64, at: Point) -> Alignment {
        Alignment {
            reference: middle(n),
            point: (at.x, at.y),
            shifts: vec![(0.0, 0.0); n],
            crop: [0.0, 0.0, 1.0, 1.0],
            aspect,
            status: Status::None,
            confidence: 0.0,
            gains: vec![],
        }
    }

    pub fn fits(&self, n: usize, aspect: f64) -> bool {
        let within = |v: &f64, most: f64| (-most..=most).contains(v);
        self.shifts.len() == n
            && self.reference == middle(n)
            && (self.aspect / aspect - 1.0).abs() <= 0.01
            && self.shifts.iter().all(|(x, y)| within(x, 1.0) && within(y, 1.0))
            && (self.gains.is_empty() || self.gains.len() == n)
            && self.gains.iter().flatten().all(|g| within(g, 4.0) && *g > 0.0)
    }
}

fn middle(n: usize) -> usize {
    n.saturating_sub(1) / 2
}

impl Plane {
    /// The plane at the size alignment works at, for a photo of w x h.
    pub fn analysis_copy(&self, w: usize, h: usize) -> Luma {
        let aw = ANALYSIS_WIDTH.min(w);
        let ah = scaled_height(w, h, aw);
        let shrink = (self.w / aw).min(self.h / ah);
        if shrink > 1 { self.reduce(shrink).resize_box(aw, ah) } else { self.packed().resize_box(aw, ah) }
    }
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

/// Also whether it had to move away from the point asked for.
fn nearest_detail(l: &Luma, cx: f64, cy: f64, p: usize, rx: usize, ry: usize) -> Option<((usize, usize), bool)> {
    let at = corner_near(l, cx, cy, p);
    if has_unique_detail(l, at, p, rx, ry) {
        return Some((at, false));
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
                return Some((at, true));
            }
        }
        k += 1.0;
    }
    None
}

fn from_evenly_spaced_neighbours(shifts: &[Option<(i64, i64)>], lens: usize, reference: usize) -> Option<(i64, i64)> {
    let step = |i: usize| i as f64 - reference as f64;
    let seen: Vec<_> =
        shifts.iter().enumerate().filter(|(i, _)| *i != reference).filter_map(|(i, s)| Some((step(i), (*s)?))).collect();
    let fit = |axis: fn((i64, i64)) -> i64| {
        let per_step =
            seen.iter().map(|&(st, s)| axis(s) as f64 * st).sum::<f64>() / seen.iter().map(|(st, _)| st * st).sum::<f64>();
        let off = seen.iter().any(|&(st, s)| (axis(s) as f64 - per_step * st).abs() > (0.25 * per_step.abs()).max(2.0));
        (!off).then(|| round(per_step * step(lens)))
    };
    Some((fit(|s| s.0)?, fit(|s| s.1)?))
}

/// Where the point sits in every frame, from their small copies. `aspect` is the photos' own.
pub fn find(lum: &[&Luma], at: Point, aspect: f64) -> Alignment {
    try_find(lum, at, aspect).unwrap_or_else(|| Alignment::none(lum.len(), aspect, at))
}

fn is_reliable(m: &Match) -> bool {
    m.best >= MATCH_SCORE_MIN && m.best - m.second >= MATCH_LEAD_MIN && !m.edge
}

fn try_find(lum: &[&Luma], at: Point, aspect: f64) -> Option<Alignment> {
    let n = lum.len();
    let reference = middle(n);
    let p = round(PATCH_SIDE_FRAC * ANALYSIS_WIDTH as f64) as usize;
    let (aw, ah) = lum.first().map(|l| (l.w, l.h)).filter(|&(w, h)| n > 1 && w.min(h) >= 2 * p)?;
    let (fw, fh) = (aw as f64, ah as f64);
    let ry = round(SEARCH_Y_FRAC * fh).max(1) as usize;
    let rx = |steps: usize| round(SEARCH_X_FRAC_PER_LENS * fw * steps as f64).max(1) as usize;
    let source = at.frame.unwrap_or(reference);
    let half = p as f64 / 2.0;
    let (mut spot, moved) = nearest_detail(lum[source], at.x * fw, at.y * fh, p, rx(1), ry)?;
    if source != reference {
        let m = match_centred(lum[source], lum[reference], spot, p, rx(source.abs_diff(reference)), ry);
        if !is_reliable(&m) {
            return None;
        }
        spot = corner_near(lum[reference], (spot.0 as i64 + m.dx) as f64 + half, (spot.1 as i64 + m.dy) as f64 + half, p);
    }
    let found: Vec<Option<Match>> = (0..n)
        .into_par_iter()
        .map(|i| {
            (i != reference)
                .then(|| match_centred(lum[reference], lum[i], spot, p, rx(i.abs_diff(reference)), ry))
                .filter(is_reliable)
        })
        .collect();
    let confidence = found.iter().flatten().map(|m| m.best).reduce(f64::min)?;
    let mut shifts: Vec<Option<(i64, i64)>> = found.iter().map(|m| m.as_ref().map(|m| (m.dx, m.dy))).collect();
    shifts[reference] = Some((0, 0));
    let bad: Vec<usize> = (0..n).filter(|&i| shifts[i].is_none()).collect();
    match bad[..] {
        [] => {}
        [i] if n >= 3 => shifts[i] = Some(from_evenly_spaced_neighbours(&shifts, i, reference)?),
        _ => return None,
    }
    let shifts: Vec<(i64, i64)> = shifts.into_iter().flatten().collect();
    let [l, t, r, b] = crop_boxes(aw, ah, &shifts)?[reference].map(|v| v as f64);
    Some(Alignment {
        reference,
        point: ((spot.0 as f64 + half) / fw, (spot.1 as f64 + half) / fh),
        shifts: shifts.into_iter().map(|(dx, dy)| (dx as f64 / fw, dy as f64 / fh)).collect(),
        crop: [l / fw, t / fh, r / fw, b / fh],
        aspect,
        status: if moved { Status::Moved } else { Status::Aligned },
        confidence,
        gains: vec![],
    })
}

fn match_near(a: &Plane, b: &Plane, (x, y): (i64, i64), p: i64, (dx0, dy0): (i64, i64), r: i64, k: i64) -> Option<(i64, i64)> {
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
    let shrunk = |f: &Plane| {
        let l = f.crop(area);
        if k > 1 { Plane::from(l).reduce(k as usize) } else { l }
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
pub fn refine(frames: &[&Plane], al: &Alignment) -> Vec<(i64, i64)> {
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
        if i == al.reference || al.status == Status::None {
            return (0, 0);
        }
        let mut d = (round(al.shifts[i].0 * w as f64), round(al.shifts[i].1 * h as f64));
        for &(k, r) in &steps {
            match match_near(frames[al.reference], frames[i], at, p, d, r, k) {
                Some(m) => d = m,
                None => break,
            }
        }
        d
    };
    (0..frames.len()).into_par_iter().map(fine).collect()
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
    let small: Vec<Rgb> = frames.par_iter().map(|f| f.resize_box(to, size)).collect();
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
    let mid = v.len() / 2;
    let even = v.len().is_multiple_of(2);
    let (below, &mut middle, _) = v.select_nth_unstable_by(mid, f64::total_cmp);
    if even { (below.iter().fold(f64::MIN, |a, &b| a.max(b)) + middle) / 2.0 } else { middle }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_very_tall_photo_keeps_its_shape_on_32_bits() {
        assert_eq!(scaled_height(500, 100_000, 42_950), 8_590_000);
        assert_eq!(scaled_height(1, 50_000_000, 65_535), usize::try_from(3_276_750_000_000u64).unwrap_or(usize::MAX));
    }
}
