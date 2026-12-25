use crate::frame::{Frame, Scratch};
use rayon::prelude::*;

const SAMPLE_PIXELS: usize = 1 << 20;
const KMEANS_PASSES: usize = 3;

pub struct Pal {
    n: usize,
    r: [i32; 256],
    g: [i32; 256],
    b: [i32; 256],
    fr: [f32; 256],
    fg: [f32; 256],
    fb: [f32; 256],
}

impl Pal {
    pub fn new(bytes: &[u8]) -> Option<Pal> {
        if bytes.is_empty() || bytes.len() > 768 || !bytes.len().is_multiple_of(3) {
            return None;
        }
        let mut p =
            Pal { n: bytes.len() / 3, r: [0; 256], g: [0; 256], b: [0; 256], fr: [FAR; 256], fg: [FAR; 256], fb: [FAR; 256] };
        for (i, c) in bytes.as_chunks::<3>().0.iter().enumerate() {
            [p.r[i], p.g[i], p.b[i]] = c.map(i32::from);
            [p.fr[i], p.fg[i], p.fb[i]] = c.map(f32::from);
        }
        Some(p)
    }
}

fn sum_of_squares<T: Copy + std::ops::Mul<Output = T> + std::ops::Add<Output = T>>(a: T, b: T, c: T) -> T {
    a * a + b * b + c * c
}

/// Unused palette slots hold this, so far away that they never win.
const FAR: f32 = 1e9;

#[inline(always)]
fn nearest_f(fr: &[f32; 256], fg: &[f32; 256], fb: &[f32; 256], r: f32, g: f32, b: f32) -> usize {
    let d: [f32; 256] = std::array::from_fn(|i| sum_of_squares(fr[i] - r, fg[i] - g, fb[i] - b));
    let mut m = [f32::MAX; 8];
    for l in d.as_chunks::<8>().0 {
        for j in 0..8 {
            m[j] = if l[j] < m[j] { l[j] } else { m[j] };
        }
    }
    let low = m.iter().fold(f32::MAX, |a, &b| if b < a { b } else { a });
    d.iter().position(|&v| v == low).unwrap_or(0)
}

#[cold]
#[inline(never)]
fn nearest(p: &Pal, r: u8, g: u8, b: u8) -> u8 {
    nearest_f(&p.fr, &p.fg, &p.fb, r.into(), g.into(), b.into()) as u8
}

const CSET: usize = 1024;
struct ColorSet {
    key: [u32; CSET],
    idx: [u8; CSET],
    n: usize,
}

impl ColorSet {
    fn new() -> Self {
        ColorSet { key: [0; CSET], idx: [0; CSET], n: 0 }
    }

    #[inline(always)]
    fn slot(&self, c: u32) -> usize {
        let mut h = (c.wrapping_mul(2654435761) >> 22) as usize;
        while self.key[h] != 0 && self.key[h] != c + 1 {
            h = (h + 1) & (CSET - 1);
        }
        h
    }

    fn add_if_room(&mut self, c: u32, cap: usize) -> bool {
        let h = self.slot(c);
        if self.key[h] != 0 {
            return true;
        }
        if self.n == cap {
            return false;
        }
        self.key[h] = c + 1;
        self.idx[h] = self.n as u8;
        self.n += 1;
        true
    }

    #[inline(always)]
    fn find(&self, c: u32) -> Option<u8> {
        let h = self.slot(c);
        (self.key[h] != 0).then_some(self.idx[h])
    }
}

#[inline(always)]
fn pack([r, g, b]: [u8; 3]) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

fn exact_palette(frames: &[Frame], k: usize) -> Option<Vec<[u8; 3]>> {
    let mut cs = ColorSet::new();
    let (mut scratch, mut row) = (Scratch::default(), vec![0; frames[0].w]);
    for f in frames {
        for y in 0..f.h {
            f.row(y, &mut scratch, &mut row);
            let mut prev = u32::MAX;
            for &c in &row {
                if c != prev && !cs.add_if_room(c, k) {
                    return None;
                }
                prev = c;
            }
        }
    }
    let mut cols: Vec<[u8; 3]> =
        cs.key.iter().filter(|&&k| k != 0).map(|k| std::array::from_fn(|c| ((k - 1) >> (8 * c)) as u8)).collect();
    cols.sort_unstable();
    Some(cols)
}

/// n, r, g, b, q (sum of squares)
type Moments = [i64; 5];
#[derive(Clone, Copy)]
struct WuBox {
    lo_excl: [usize; 3],
    hi_incl: [usize; 3],
    sse: f64,
}

fn mi(r: usize, g: usize, b: usize) -> usize {
    (r * 33 + g) * 33 + b
}

fn vol(m: &[Moments], x: &WuBox) -> Moments {
    let ([r0, g0, b0], [r1, g1, b1]) = (x.lo_excl, x.hi_incl);
    let (a, b, c, d) = (&m[mi(r1, g1, b1)], &m[mi(r1, g1, b0)], &m[mi(r1, g0, b1)], &m[mi(r1, g0, b0)]);
    let (e, f, g, h) = (&m[mi(r0, g1, b1)], &m[mi(r0, g1, b0)], &m[mi(r0, g0, b1)], &m[mi(r0, g0, b0)]);
    std::array::from_fn(|i| a[i] - b[i] - c[i] + d[i] - e[i] + f[i] + g[i] - h[i])
}

fn tightness(v: &Moments) -> f64 {
    sum_of_squares(v[1] as f64, v[2] as f64, v[3] as f64) / v[0] as f64
}

fn sse(v: &Moments) -> f64 {
    if v[0] == 0 { 0.0 } else { v[4] as f64 - tightness(v) }
}

fn wu_cut(m: &[Moments], x: &mut WuBox) -> Option<WuBox> {
    let whole = vol(m, x);
    let mut best = -1.0;
    let mut at = None;
    for ax in 0..3 {
        for cut in x.lo_excl[ax] + 1..x.hi_incl[ax] {
            let mut l = *x;
            l.hi_incl[ax] = cut;
            let lv = vol(m, &l);
            let rv: Moments = std::array::from_fn(|i| whole[i] - lv[i]);
            if lv[0] == 0 || rv[0] == 0 {
                continue;
            }
            let s = tightness(&lv) + tightness(&rv);
            if s > best {
                best = s;
                at = Some((ax, cut));
            }
        }
    }
    let (ax, cut) = at?;
    let mut y = *x;
    x.hi_incl[ax] = cut;
    y.lo_excl[ax] = cut;
    x.sse = sse(&vol(m, x));
    y.sse = sse(&vol(m, &y));
    Some(y)
}

/// About `SAMPLE_PIXELS` of the pixels: evenly spread rows, and evenly spread pixels of those when
/// the photos have too few rows to skip.
fn sample_histogram(frames: &[Frame]) -> Vec<Moments> {
    let pixels: usize = frames.iter().map(|f| f.w * f.h).sum();
    let step = (pixels / SAMPLE_PIXELS).max(1);
    let one = |f: &Frame| {
        let down = step.min(f.h / 16).max(1);
        let across = (step / down).clamp(1, f.w);
        let mut hist = vec![[0i64; 5]; 32 * 32 * 32];
        let (mut scratch, mut row) = (Scratch::default(), vec![0; f.w]);
        for y in (down / 2..f.h).step_by(down) {
            f.row(y, &mut scratch, &mut row);
            for &p in row[across / 2..].iter().step_by(across) {
                let [r, g, b] = [p & 255, p >> 8 & 255, p >> 16].map(i64::from);
                let c = &mut hist[((r as usize >> 3) << 10) | ((g as usize >> 3) << 5) | (b as usize >> 3)];
                for (s, v) in c.iter_mut().zip([1, r, g, b, r * r + g * g + b * b]) {
                    *s += v;
                }
            }
        }
        hist
    };
    let add = |mut a: Vec<Moments>, b: Vec<Moments>| {
        a.as_flattened_mut().iter_mut().zip(b.as_flattened()).for_each(|(a, b)| *a += b);
        a
    };
    frames.par_iter().map(one).reduce_with(add).unwrap_or_default()
}

fn accumulate(hist: &[Moments]) -> Vec<Moments> {
    let mut m = vec![[0i64; 5]; 33 * 33 * 33];
    for r in 1..=32 {
        let mut area = [[0i64; 5]; 33];
        for g in 1..=32 {
            let mut line = [0i64; 5];
            for b in 1..=32 {
                let c = &hist[((r - 1) << 10) | ((g - 1) << 5) | (b - 1)];
                let up = m[mi(r - 1, g, b)];
                let d = &mut m[mi(r, g, b)];
                for i in 0..5 {
                    line[i] += c[i];
                    area[b][i] += line[i];
                    d[i] = up[i] + area[b][i];
                }
            }
        }
    }
    m
}

fn split_worst_boxes(m: &[Moments], k: usize) -> Vec<WuBox> {
    let mut all = WuBox { lo_excl: [0; 3], hi_incl: [32; 3], sse: 0.0 };
    all.sse = sse(&vol(m, &all));
    let mut boxes = vec![all];
    while boxes.len() < k {
        let (mut pick, mut worst) = (None, 0.0);
        for (i, b) in boxes.iter().enumerate() {
            if b.sse > worst {
                (pick, worst) = (Some(i), b.sse);
            }
        }
        let Some(i) = pick else { break };
        match wu_cut(m, &mut boxes[i]) {
            Some(y) => boxes.push(y),
            None => boxes[i].sse = 0.0,
        }
    }
    boxes
}

fn fitted_palette(frames: &[Frame], k: usize) -> Vec<[u8; 3]> {
    let mut bins = sample_histogram(frames);
    let m = accumulate(&bins);
    let boxes = split_worst_boxes(&m, k);
    let mean = |v: &Moments, c: usize| (v[c] as f64 / v[0] as f64) as f32;
    let vols: Vec<Moments> = boxes.iter().map(|b| vol(&m, b)).collect();
    let mut cols: [[f32; 256]; 3] = std::array::from_fn(|c| std::array::from_fn(|i| vols.get(i).map_or(FAR, |v| mean(v, c + 1))));
    bins.retain(|b| b[0] != 0);
    let means: Vec<[f32; 3]> = bins.iter().map(|b| [1, 2, 3].map(|c| mean(b, c))).collect();
    for _ in 0..KMEANS_PASSES {
        let near = |bins: &[Moments], means: &[[f32; 3]]| {
            let mut sums = vec![[0i64; 4]; boxes.len()];
            for (b, m) in bins.iter().zip(means) {
                let best = nearest_f(&cols[0], &cols[1], &cols[2], m[0], m[1], m[2]);
                for i in 0..4 {
                    sums[best][i] += b[i];
                }
            }
            sums
        };
        let sums = bins
            .par_chunks(512)
            .zip(means.par_chunks(512))
            .map(|(b, m)| near(b, m))
            .reduce_with(|mut a, b| {
                a.as_flattened_mut().iter_mut().zip(b.as_flattened()).for_each(|(a, b)| *a += b);
                a
            })
            .unwrap_or_default();
        for (i, s) in sums.iter().enumerate().filter(|(_, s)| s[0] > 0) {
            for c in 0..3 {
                cols[c][i] = (s[c + 1] as f64 / s[0] as f64) as f32;
            }
        }
    }
    (0..boxes.len()).map(|i| [0, 1, 2].map(|c| (cols[c][i] + 0.5) as u8)).collect()
}

/// One shared palette of at most `k` colours, and whether it holds every colour exactly.
pub fn palette(frames: &[Frame], k: usize) -> (Vec<[u8; 3]>, bool) {
    match exact_palette(frames, k) {
        Some(p) => (p, true),
        None => (fitted_palette(frames, k), false),
    }
}

pub fn remap(rgb: &[u8], p: &Pal) -> Vec<u8> {
    let mut cs = ColorSet::new();
    for i in 0..p.n {
        cs.add_if_room(pack([p.r[i] as u8, p.g[i] as u8, p.b[i] as u8]), 256);
    }
    let px = rgb.as_chunks::<3>().0;
    px.iter().map(|&c| cs.find(pack(c)).unwrap_or_else(|| nearest(p, c[0], c[1], c[2]))).collect()
}

/// A run of LZW codes, LSB first, that needn't end on a whole byte.
#[derive(PartialEq)]
pub struct Bits {
    bytes: Vec<u8>,
    len: usize,
}

impl Bits {
    pub fn new(bytes: Vec<u8>, len: usize) -> Bits {
        Bits { bytes, len }
    }
}

pub struct BitWriter {
    out: Vec<u8>,
    pos: usize,
    acc: u64,
    nbits: u32,
}

impl BitWriter {
    /// Codes are at most 12 bits: one per pixel, plus clears.
    pub fn new(pixels: usize) -> Self {
        BitWriter { out: vec![0; 12 * (pixels + pixels / 3000 + 8) / 8 + 16], pos: 0, acc: 0, nbits: 0 }
    }

    #[inline(always)]
    pub fn emit(&mut self, code: u32, size: u32) {
        self.acc |= (code as u64) << self.nbits;
        self.nbits += size;
        if self.nbits >= 32 {
            self.out[self.pos..self.pos + 4].copy_from_slice(&(self.acc as u32).to_le_bytes());
            self.pos += 4;
            self.acc >>= 32;
            self.nbits -= 32;
        }
    }

    pub fn finish(mut self) -> Bits {
        self.out.truncate(self.pos);
        self.out.extend(&self.acc.to_le_bytes()[..self.nbits.div_ceil(8) as usize]);
        Bits { bytes: self.out, len: self.pos * 8 + self.nbits as usize }
    }
}

/// GIF image data from a frame's strips: one code stream, in length-prefixed blocks.
pub fn join(strips: &[Bits], min: u32) -> Vec<u8> {
    let mut all = Vec::with_capacity(strips.iter().map(|s| s.bytes.len() + 1).sum());
    let mut total = 0;
    for s in strips {
        let used = total % 8;
        if used == 0 {
            all.extend(&s.bytes);
        } else {
            let mut carry = all.pop().unwrap_or(0);
            all.extend(s.bytes.iter().map(|&b| {
                let whole = carry | b << used;
                carry = b >> (8 - used);
                whole
            }));
            all.push(carry);
        }
        total += s.len;
        all.truncate(total.div_ceil(8));
    }
    let mut out = Vec::with_capacity(all.len() + all.len() / 255 + 3);
    out.push(min as u8);
    for block in all.chunks(255) {
        out.push(block.len() as u8);
        out.extend(block);
    }
    out.push(0);
    out
}

const HBITS: u32 = 14;
const HSIZE: usize = 1 << HBITS;
const MAX_CODES: usize = 4096;

struct Lzw {
    b: BitWriter,
    clear: u32,
    next: u32,
    gen_: u32,
    prefix: u32,
    size: u32,
    min: u32,
    keys: Box<[u32; HSIZE]>,
    codes: Box<[u16; HSIZE]>,
}

impl Lzw {
    fn new(min: u32, first: u8, pixels: usize) -> Self {
        let clear = 1 << min;
        let mut z = Lzw {
            b: BitWriter::new(pixels),
            clear,
            next: clear + 2,
            gen_: 1,
            prefix: first.into(),
            size: min + 1,
            min,
            keys: Box::new([0; HSIZE]),
            codes: Box::new([0; HSIZE]),
        };
        z.b.emit(clear, z.size);
        z
    }

    #[inline(always)]
    fn find_child(&self, c: u8) -> Result<u32, usize> {
        let key = self.prefix << 8 | c as u32;
        let tag = self.gen_ << 20 | key;
        let mut hp = (key.wrapping_mul(2654435761) >> (32 - HBITS)) as usize;
        loop {
            let s = self.keys[hp];
            if s >> 20 != self.gen_ {
                return Err(hp);
            }
            if s == tag {
                return Ok(self.codes[hp].into());
            }
            hp = (hp + 1) & (HSIZE - 1);
        }
    }

    #[inline(always)]
    fn end_string(&mut self, c: u8, slot: usize) {
        self.b.emit(self.prefix, self.size);
        let code = self.next;
        self.next += 1;
        self.keys[slot] = self.gen_ << 20 | self.prefix << 8 | c as u32;
        self.codes[slot] = code as u16;
        if self.next > 1 << self.size && self.size < 12 {
            self.size += 1;
        }
        if self.next as usize == MAX_CODES {
            self.restart();
        }
        self.prefix = c.into();
    }

    /// Inlined on purpose: a call taking &mut self would keep the whole state out of registers.
    #[inline(always)]
    fn restart(&mut self) {
        self.b.emit(self.clear, self.size);
        self.size = self.min + 1;
        self.next = self.clear + 2;
        self.gen_ += 1;
        if self.gen_ == 4096 {
            self.keys.fill(0);
            self.gen_ = 1;
        }
    }

    fn finish(mut self) -> Bits {
        self.b.emit(self.prefix, self.size);
        // a GIF decoder adds one more table entry on reading the last string, which may widen the next code
        let wider = self.next == 1 << self.size && self.size < 12;
        self.b.emit(self.clear + 1, self.size + wider as u32);
        self.b.finish()
    }
}

/// A whole frame whose colours are all in the palette.
pub fn encode_exact(rgb: &[u8], p: &Pal, min: u32) -> Bits {
    let idx = remap(rgb, p);
    let mut z = Lzw::new(min, idx[0], idx.len());
    for &c in &idx[1..] {
        match z.find_child(c) {
            Ok(code) => z.prefix = code,
            Err(slot) => z.end_string(c, slot),
        }
    }
    z.finish()
}

const OFF_FRAME: f64 = -2.0;

pub struct Search {
    pub x: usize,
    pub y: usize,
    pub size: usize,
    pub dx0: i64,
    pub dy0: i64,
    pub rx: usize,
    pub ry: usize,
}

pub struct Match {
    pub dx: i64,
    pub dy: i64,
    pub best: f64,
    pub second: f64,
    pub edge: bool,
}

/// Where the patch of `a` sits in `b`. The patch must lie inside the w x h frame.
pub fn match_patch(a: &[u8], b: &[u8], w: usize, h: usize, s: &Search) -> Match {
    let (size, rx, ry) = (s.size, s.rx.min(w), s.ry.min(h));
    let (gw, gh) = (2 * rx + 1, 2 * ry + 1);
    let n = (size * size) as f64;
    let (mut sp, mut spp) = (0i64, 0i64);
    for j in 0..size {
        for &p in &a[(s.y + j) * w + s.x..][..size] {
            sp += p as i64;
            spp += p as i64 * p as i64;
        }
    }
    let pvar = spp as f64 - sp as f64 * sp as f64 / n;
    let (ox0, oy0) = (s.x as i64 + s.dx0 - rx as i64, s.y as i64 + s.dy0 - ry as i64);
    let mut grid = vec![OFF_FRAME; gw * gh];
    grid.par_chunks_mut(gw).enumerate().for_each(|(gy, line)| {
        for (gx, score) in line.iter_mut().enumerate() {
            let (ox, oy) = (ox0 + gx as i64, oy0 + gy as i64);
            if ox < 0 || oy < 0 || ox + size as i64 > w as i64 || oy + size as i64 > h as i64 {
                continue;
            }
            let (mut sq, mut sqq, mut spq) = (0i64, 0i64, 0i64);
            for j in 0..size {
                let pr = &a[(s.y + j) * w + s.x..][..size];
                let qr = &b[(oy as usize + j) * w + ox as usize..][..size];
                let (mut rq, mut rqq, mut rpq) = (0u32, 0u32, 0u32);
                let mut add = |p: &[u8], q: &[u8]| {
                    rq += q.iter().map(|&q| q as u32).sum::<u32>();
                    rqq += q.iter().map(|&q| q as u32 * q as u32).sum::<u32>();
                    rpq += p.iter().zip(q).map(|(&p, &q)| p as u32 * q as u32).sum::<u32>();
                };
                let ((pc, pt), (qc, qt)) = (pr.as_chunks::<16>(), qr.as_chunks::<16>());
                for (p, q) in pc.iter().zip(qc) {
                    add(p, q);
                }
                add(pt, qt);
                sq += rq as i64;
                sqq += rqq as i64;
                spq += rpq as i64;
            }
            let qvar = sqq as f64 - sq as f64 * sq as f64 / n;
            let cov = spq as f64 - sp as f64 * sq as f64 / n;
            *score = if pvar <= 0.0 || qvar <= 0.0 { 0.0 } else { cov / (pvar * qvar).sqrt() };
        }
    });
    let mut peak: Option<(usize, f64)> = None;
    for (i, &g) in grid.iter().enumerate() {
        if g > OFF_FRAME && peak.is_none_or(|(_, best)| g > best) {
            peak = Some((i, g));
        }
    }
    let Some((at, best)) = peak else {
        return Match { dx: s.dx0, dy: s.dy0, best: -1.0, second: -1.0, edge: true };
    };
    let (bx, by) = (at % gw, at / gw);
    let off = |gx: usize, gy: usize| gx < gw && gy < gh && grid[gy * gw + gx] <= OFF_FRAME;
    let edge = off(bx.wrapping_sub(1), by) || off(bx + 1, by) || off(bx, by.wrapping_sub(1)) || off(bx, by + 1);
    let rad = (size / 4).max(2);
    let mut second = -1.0;
    for (i, &g) in grid.iter().enumerate() {
        if ((i % gw).abs_diff(bx) > rad || (i / gw).abs_diff(by) > rad) && g > OFF_FRAME && g > second {
            second = g;
        }
    }
    Match { dx: s.dx0 - rx as i64 + bx as i64, dy: s.dy0 - ry as i64 + by as i64, best, second, edge }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 320;
    const H: usize = 240;

    /// Smooth random blobs, so nearby offsets score alike and far ones don't.
    fn texture() -> Vec<u8> {
        let mut seed = 7u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as f64
        };
        let grid: Vec<f64> = (0..41 * 31).map(|_| random()).collect();
        let at = |x: usize, y: usize| {
            let (gx, gy, fx, fy) = (x / 8, y / 8, (x % 8) as f64 / 8.0, (y % 8) as f64 / 8.0);
            let g = |dx: usize, dy: usize| grid[(gy + dy) * 41 + gx + dx];
            (g(0, 0) * (1.0 - fx) + g(1, 0) * fx) * (1.0 - fy) + (g(0, 1) * (1.0 - fx) + g(1, 1) * fx) * fy
        };
        (0..W * H).map(|i| at(i % W, i / W) as u8).collect()
    }

    fn shifted(im: &[u8], dx: i64, dy: i64) -> Vec<u8> {
        (0..(W * H) as i64)
            .map(|i| {
                let (x, y) = (i % W as i64 - dx, i / W as i64 - dy);
                if (0..W as i64).contains(&x) && (0..H as i64).contains(&y) { im[(y * W as i64 + x) as usize] } else { 128 }
            })
            .collect()
    }

    fn search(x: usize, rx: usize, ry: usize) -> Search {
        Search { x, y: 80, size: 32, dx0: 0, dy0: 0, rx, ry }
    }

    #[test]
    fn match_finds_a_shift_through_a_change_of_brightness_and_contrast() {
        let a = texture();
        let b: Vec<u8> = shifted(&a, 17, -3).iter().map(|&v| (v as f64 * 0.7 + 30.0) as u8).collect();
        let m = match_patch(&a, &b, W, H, &search(100, 40, 8));
        assert_eq!((m.dx, m.dy, m.edge), (17, -3, false));
        assert!(m.best > 0.98 && m.second < m.best - 0.1);
    }

    #[test]
    fn match_reports_a_rival_spot_on_a_repeating_pattern() {
        let stripes: Vec<u8> = (0..W * H).map(|i| (i % W / 6 % 2 * 255) as u8).collect();
        assert!(match_patch(&stripes, &stripes, W, H, &search(100, 40, 8)).second > 0.9);
    }

    #[test]
    fn match_flags_a_best_spot_at_the_frame_edge() {
        let a = texture();
        assert!(match_patch(&a, &shifted(&a, -6, 0), W, H, &search(0, 10, 2)).edge);
    }

    #[test]
    fn match_scores_a_flat_patch_zero() {
        assert_eq!(match_patch(&[90; W * H], &texture(), W, H, &search(100, 40, 8)).best, 0.0);
    }
}
