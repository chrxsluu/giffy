use std::hint::select_unpredictable;

pub const LUT_SIZE: usize = 64 * 64 * 64;
const SAMPLE_PIXELS: u64 = 1 << 20;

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
        let mut p = Pal { n: bytes.len() / 3, r: [0; 256], g: [0; 256], b: [0; 256], fr: [FAR; 256], fg: [FAR; 256], fb: [FAR; 256] };
        for (i, c) in bytes.as_chunks::<3>().0.iter().enumerate() {
            [p.r[i], p.g[i], p.b[i]] = c.map(i32::from);
            [p.fr[i], p.fg[i], p.fb[i]] = c.map(f32::from);
        }
        Some(p)
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// Clang fuses `a*a + b*b + c*c` this way where the CPU has FMA; k-means ties depend on it.
macro_rules! sum_sq {
    ($a:expr, $b:expr, $c:expr) => {{
        let (a, b, c) = ($a, $b, $c);
        if cfg!(any(target_arch = "aarch64", target_feature = "fma")) {
            c.mul_add(c, a.mul_add(a, b * b))
        } else {
            a * a + b * b + c * c
        }
    }};
}

/// Unused palette slots hold this, so far away that they never win.
const FAR: f32 = 1e9;

#[inline(always)]
fn nearest_f(fr: &[f32; 256], fg: &[f32; 256], fb: &[f32; 256], r: f32, g: f32, b: f32) -> usize {
    let d: [f32; 256] = std::array::from_fn(|i| sum_sq!(fr[i] - r, fg[i] - g, fb[i] - b));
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

pub type Lut = [u8; LUT_SIZE];
pub const LUT_SLICES: usize = 16;

/// One slice of the nearest-colour table, by blocks of 4 x 4 x 4 entries: only colours that could
/// win somewhere in the block are compared for its entries.
pub fn lut_slice(p: &Pal, slice: usize) -> Vec<u8> {
    let mut out = vec![0; LUT_SIZE / LUT_SLICES];
    let nearest_and_farthest_squared = |c: &[i32; 256], lo: i32| -> [[i32; 256]; 2] {
        let hi = lo + 12;
        let near = std::array::from_fn(|i| (lo - c[i]).max(c[i] - hi).max(0).pow(2));
        [near, std::array::from_fn(|i| (c[i] - lo).max(hi - c[i]).pow(2))]
    };
    let at = |v: usize| v as i32 * 16 + 2;
    let ([near_r, far_r], green, blue) = (
        nearest_and_farthest_squared(&p.r, at(slice)),
        std::array::from_fn::<_, 16, _>(|v| nearest_and_farthest_squared(&p.g, at(v))),
        std::array::from_fn::<_, 16, _>(|v| nearest_and_farthest_squared(&p.b, at(v))),
    );
    for (cg, [near_g, far_g]) in green.iter().enumerate() {
        for (cb, [near_b, far_b]) in blue.iter().enumerate() {
            let near: [i32; 256] = std::array::from_fn(|i| near_r[i] + near_g[i] + near_b[i]);
            let far: [i32; 256] = std::array::from_fn(|i| far_r[i] + far_g[i] + far_b[i]);
            let bound = far[..p.n].iter().fold(i32::MAX, |a, &b| a.min(b));
            // distance << 8 | index, so the smallest is the nearest, and the first of equals
            let mut best = [u32::MAX; 64];
            for i in (0..p.n).filter(|&i| near[i] <= bound) {
                let d = |c: i32, lo: i32| std::array::from_fn::<_, 4, _>(|s| (lo + 4 * s as i32 - c).pow(2) as u32);
                let (dr, dg, db) = (d(p.r[i], at(slice)), d(p.g[i], at(cg)), d(p.b[i], at(cb)));
                for (e, b) in best.iter_mut().enumerate() {
                    *b = (*b).min((dr[e >> 4] + dg[e >> 2 & 3] + db[e & 3]) << 8 | i as u32);
                }
            }
            for (e, b) in best.iter().enumerate() {
                out[(e >> 4) << 12 | (cg * 4 + (e >> 2 & 3)) << 6 | (cb * 4 + (e & 3))] = *b as u8;
            }
        }
    }
    out
}

#[inline(always)]
fn lut_get(lut: &Lut, v: [i32; 3]) -> u8 {
    let [r, g, b] = v.map(|v| v as u8 as usize >> 2);
    lut[r << 12 | g << 6 | b]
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
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

fn exact_palette(frames: &[&[u8]], k: usize) -> Option<Vec<u8>> {
    let mut cs = ColorSet::new();
    for f in frames {
        let mut prev = u32::MAX;
        for &px in f.as_chunks::<3>().0 {
            let c = pack(px);
            if c == prev {
                continue;
            }
            prev = c;
            if !cs.add_if_room(c, k) {
                return None;
            }
        }
    }
    let mut cols: Vec<u32> = cs.key.iter().filter(|&&k| k != 0).map(|k| k - 1).collect();
    cols.sort_unstable();
    Some(cols.iter().flat_map(|c| [(c >> 16) as u8, (c >> 8) as u8, *c as u8]).collect())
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
    sum_sq!(v[1] as f64, v[2] as f64, v[3] as f64) / v[0] as f64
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

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn sample_histogram(frames: &[&[u8]], npix: usize, w: usize) -> Vec<Moments> {
    let mut stride = ((npix * frames.len()) as u64 / SAMPLE_PIXELS).max(1);
    while gcd(stride, w as u64) != 1 {
        stride += 1;
    }
    let stride = stride as usize;
    let mut hist = vec![[0i64; 5]; 32 * 32 * 32];
    let mut first = 0;
    for f in frames {
        let px = f.as_chunks::<3>().0;
        for &p in px[first.min(npix)..].iter().step_by(stride) {
            let [r, g, b] = p.map(i64::from);
            let c = &mut hist[((r as usize >> 3) << 10) | ((g as usize >> 3) << 5) | (b as usize >> 3)];
            for (s, v) in c.iter_mut().zip([1, r, g, b, r * r + g * g + b * b]) {
                *s += v;
            }
        }
        let past = npix.saturating_sub(first).div_ceil(stride) * stride + first;
        first = past - npix;
    }
    hist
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

fn fitted_palette(frames: &[&[u8]], npix: usize, w: usize, k: usize) -> Vec<u8> {
    let mut bins = sample_histogram(frames, npix, w);
    let m = accumulate(&bins);
    let boxes = split_worst_boxes(&m, k);
    let mean = |v: &Moments, c: usize| (v[c] as f64 / v[0] as f64) as f32;
    let vols: Vec<Moments> = boxes.iter().map(|b| vol(&m, b)).collect();
    let mut cols: [[f32; 256]; 3] =
        std::array::from_fn(|c| std::array::from_fn(|i| vols.get(i).map_or(FAR, |v| mean(v, c + 1))));
    bins.retain(|b| b[0] != 0);
    let mut sums = vec![[0i64; 4]; boxes.len()];
    for b in &bins {
        let best = nearest_f(&cols[0], &cols[1], &cols[2], mean(b, 1), mean(b, 2), mean(b, 3));
        for i in 0..4 {
            sums[best][i] += b[i];
        }
    }
    for (i, s) in sums.iter().enumerate().filter(|(_, s)| s[0] > 0) {
        for c in 0..3 {
            cols[c][i] = (s[c + 1] as f64 / s[0] as f64) as f32;
        }
    }
    (0..boxes.len()).flat_map(|i| [0, 1, 2].map(|c| (cols[c][i] + 0.5) as u8)).collect()
}

/// One shared palette of at most `k` colours, and whether it holds every colour exactly.
/// Every frame must be `w * h * 3` bytes.
pub fn palette(frames: &[&[u8]], w: usize, h: usize, k: usize) -> (Vec<u8>, bool) {
    match exact_palette(frames, k) {
        Some(p) => (p, true),
        None => (fitted_palette(frames, w * h, w, k), false),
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
pub struct Bits {
    bytes: Vec<u8>,
    len: usize,
}

struct BitWriter {
    out: Vec<u8>,
    pos: usize,
    acc: u64,
    nbits: u32,
}

impl BitWriter {
    /// Codes are at most 12 bits: one per pixel, plus clears.
    fn new(pixels: usize) -> Self {
        BitWriter { out: vec![0; 12 * (pixels + pixels / 3000 + 8) / 8 + 16], pos: 0, acc: 0, nbits: 0 }
    }

    #[inline(always)]
    fn emit(&mut self, code: u32, size: u32) {
        self.acc |= (code as u64) << self.nbits;
        self.nbits += size;
        if self.nbits >= 32 {
            self.out[self.pos..self.pos + 4].copy_from_slice(&(self.acc as u32).to_le_bytes());
            self.pos += 4;
            self.acc >>= 32;
            self.nbits -= 32;
        }
    }

    fn finish(mut self) -> Bits {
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
const NONE: u16 = 0xFFFF;
const MAX_CODES: usize = 4096;

/// `LISTS`: children are linked lists, so the lossy search can walk them; else a hash table.
struct Lzw<const LISTS: bool> {
    b: BitWriter,
    clear: u32,
    next: u32,
    gen_: u32,
    prefix: u32,
    size: u32,
    min: u32,
    keys: Box<[u32; HSIZE]>,
    codes: Box<[u16; HSIZE]>,
    first_child: Box<[u16; MAX_CODES]>,
    next_sibling: Box<[u16; MAX_CODES]>,
    last_index: Box<[u8; MAX_CODES]>,
}

impl<const LISTS: bool> Lzw<LISTS> {
    fn new(min: u32, first: u8, pixels: usize, opens_stream: bool) -> Self {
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
            first_child: Box::new([NONE; MAX_CODES]),
            next_sibling: Box::new([NONE; MAX_CODES]),
            last_index: Box::new([0; MAX_CODES]),
        };
        if opens_stream {
            z.b.emit(clear, z.size);
        }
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
        let parent = self.prefix as usize & (MAX_CODES - 1);
        if LISTS {
            let at = code as usize & (MAX_CODES - 1);
            self.last_index[at] = c;
            self.next_sibling[at] = self.first_child[parent];
            self.first_child[parent] = code as u16;
        } else {
            self.keys[slot] = self.gen_ << 20 | self.prefix << 8 | c as u32;
            self.codes[slot] = code as u16;
        }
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
        if LISTS {
            self.first_child.fill(NONE);
        } else {
            self.gen_ += 1;
            if self.gen_ == 4096 {
                self.keys.fill(0);
                self.gen_ = 1;
            }
        }
    }

    /// Ends with a clear code, so the next strip starts from an empty table, or the end code.
    fn finish(mut self, closes_stream: bool) -> Bits {
        self.b.emit(self.prefix, self.size);
        // a GIF decoder adds one more table entry on reading the last string, which may widen the next code
        let wider = self.next == 1 << self.size && self.size < 12;
        self.b.emit(self.clear + closes_stream as u32, self.size + wider as u32);
        self.b.finish()
    }

    /// The child string ending in `k`, else the closest one at most `lossy` further from `v` than `k` is.
    #[inline(always)]
    fn nearest_child_within(&self, p: &Pal, k: u8, v: [i32; 3], lossy: f32) -> Option<(u32, u8)> {
        let mut found = NONE;
        let mut limit = -1;
        let mut ch = self.first_child[self.prefix as usize & (MAX_CODES - 1)];
        while ch != NONE {
            let at = ch as usize & (MAX_CODES - 1);
            let s = self.last_index[at];
            if s == k {
                return Some((ch.into(), s));
            }
            if limit < 0 {
                let lim = (dist2(p, k, v) as f32).sqrt() + lossy;
                limit = (lim * lim) as i32 + 1;
            }
            let d = dist2(p, s, v);
            (limit, found) = select_unpredictable(d < limit, (d, ch), (limit, found));
            ch = self.next_sibling[at];
        }
        (found != NONE).then(|| (found.into(), self.last_index[found as usize & (MAX_CODES - 1)]))
    }
}

#[inline(always)]
fn dist2(p: &Pal, k: u8, v: [i32; 3]) -> i32 {
    let k = k as usize;
    let (r, g, b) = (p.r[k] - v[0], p.g[k] - v[1], p.b[k] - v[2]);
    r * r + g * g + b * b
}

#[derive(Clone, Copy)]
pub struct Strip {
    pub top: usize,
    pub bottom: usize,
    pub last: bool,
}

/// A whole frame whose colours are all in the palette.
pub fn encode_exact(rgb: &[u8], p: &Pal, min: u32) -> Bits {
    let idx = remap(rgb, p);
    let mut z = Lzw::<false>::new(min, idx[0], idx.len(), true);
    for &c in &idx[1..] {
        match z.find_child(c) {
            Ok(code) => z.prefix = code,
            Err(slot) => z.end_string(c, slot),
        }
    }
    z.finish(true)
}

/// Rows dithered above a strip and thrown away, so its first row gets the error it would have got.
const RUN_IN: usize = 8;

/// Dithers (error x strength/16) and LZW-encodes in one pass.
#[allow(clippy::too_many_arguments)]
pub fn encode(rgb: &[u8], w: usize, p: &Pal, lut: &Lut, min: u32, lossy: f32, strength: i32, s: Strip) -> Bits {
    let px = rgb.as_chunks::<3>().0;
    let mut err = Errors { above: [0; 3].map(|_| vec![0; w + 2]), below: [0; 3].map(|_| vec![0; w + 2]), strength };
    for row in px[s.top.saturating_sub(RUN_IN) * w..s.top * w].chunks_exact(w) {
        err.dither_row(row, p, |v| lut_get(lut, v));
    }
    let rows = &px[s.top * w..s.bottom * w];
    if lossy > 0.0 {
        let mut z = None;
        for row in rows.chunks_exact(w) {
            err.dither_row(row, p, |v| {
                let k = lut_get(lut, v);
                let Some(z) = &mut z else {
                    z = Some(Lzw::<true>::new(min, k, rows.len(), s.top == 0));
                    return k;
                };
                match z.nearest_child_within(p, k, v, lossy) {
                    Some((code, near)) => {
                        z.prefix = code;
                        near
                    }
                    None => {
                        z.end_string(k, 0);
                        k
                    }
                }
            });
        }
        return z.map_or(Bits { bytes: vec![], len: 0 }, |z| z.finish(s.last));
    }
    let mut z = None;
    for row in rows.chunks_exact(w) {
        err.dither_row(row, p, |v| {
            let k = lut_get(lut, v);
            let Some(z) = &mut z else {
                z = Some(Lzw::<false>::new(min, k, rows.len(), s.top == 0));
                return k;
            };
            match z.find_child(k) {
                Ok(code) => z.prefix = code,
                Err(slot) => z.end_string(k, slot),
            }
            k
        });
    }
    z.map_or(Bits { bytes: vec![], len: 0 }, |z| z.finish(s.last))
}

#[inline(always)]
fn add_error(c: u8, err_x256: i32) -> i32 {
    (c as i32 + ((err_x256 + 128) >> 8)).clamp(0, 255)
}

/// Floyd-Steinberg error, x 256. One plane per channel: side by side, the compiler packs them into
/// vector registers, which costs ~20% in a loop where every pixel waits for the one before it.
struct Errors {
    above: [Vec<i32>; 3],
    below: [Vec<i32>; 3],
    strength: i32,
}

impl Errors {
    /// `pick` gets each pixel's target colour and returns the palette index used for it.
    #[inline(always)]
    fn dither_row(&mut self, row: &[[u8; 3]], p: &Pal, mut pick: impl FnMut([i32; 3]) -> u8) {
        let (w, strength) = (row.len(), self.strength);
        let (to_right, to_down_left, to_down) = (7 * strength, 3 * strength, 5 * strength);
        let (mut right_r, mut right_g, mut right_b) = (0, 0, 0);
        let (mut left_r, mut left_g, mut left_b) = (0, 0, 0);
        let (mut below_r, mut below_g, mut below_b) = (0, 0, 0);
        let [in_r, in_g, in_b] = self.above.each_ref().map(|e| &e[1..=w]);
        let [out_r, out_g, out_b] = self.below.each_mut().map(|e| &mut e[..=w]);
        for (x, s) in row.iter().enumerate() {
            let v = [add_error(s[0], in_r[x] + right_r), add_error(s[1], in_g[x] + right_g), add_error(s[2], in_b[x] + right_b)];
            let i = pick(v) as usize;
            let (er, eg, eb) = (v[0] - p.r[i], v[1] - p.g[i], v[2] - p.b[i]);
            (right_r, right_g, right_b) = (to_right * er, to_right * eg, to_right * eb);
            out_r[x] = left_r + to_down_left * er;
            out_g[x] = left_g + to_down_left * eg;
            out_b[x] = left_b + to_down_left * eb;
            (left_r, left_g, left_b) = (below_r + to_down * er, below_g + to_down * eg, below_b + to_down * eb);
            (below_r, below_g, below_b) = (strength * er, strength * eg, strength * eb);
        }
        (out_r[w], out_g[w], out_b[w]) = (left_r, left_g, left_b);
        std::mem::swap(&mut self.above, &mut self.below);
    }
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
    for gy in 0..gh {
        for gx in 0..gw {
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
            grid[gy * gw + gx] = if pvar <= 0.0 || qvar <= 0.0 { 0.0 } else { cov / (pvar * qvar).sqrt() };
        }
    }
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
