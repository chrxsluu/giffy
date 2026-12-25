//! The slower encoder for palettes whose colours are too close together to pick from a table:
//! one strip at a time, comparing each pixel's exact colour with every string that could go on.
use crate::core::{BitWriter, Bits};
use crate::encoder::{RUN_IN, Strip};
use crate::frame::Scratch;

type Lut = [u8; 64 * 64 * 64];
const NONE: u16 = 0xFFFF;
const MAX_CODES: usize = 4096;

/// Colours as near as a small step count as near-twins; a photo's palette has hardly any, unless
/// it is dark or very smooth.
pub fn is_crowded(pal: &[[u8; 3]]) -> bool {
    let near = |a: &[u8; 3], b: &[u8; 3]| (0..3).map(|c| (a[c] as i32 - b[c] as i32).pow(2)).sum::<i32>() <= 36;
    let with_twins = pal.iter().filter(|a| pal.iter().filter(|b| near(a, b)).count() > 2).count();
    with_twins * 10 > pal.len()
}

struct Pal {
    r: [i32; 256],
    g: [i32; 256],
    b: [i32; 256],
}

impl Pal {
    fn new(pal: &[[u8; 3]]) -> Pal {
        let [r, g, b] = std::array::from_fn(|c| std::array::from_fn(|i| pal.get(i).map_or(0, |p| p[c] as i32)));
        Pal { r, g, b }
    }

    #[inline(always)]
    fn dist2(&self, k: u8, v: [i32; 3]) -> i32 {
        let k = k as usize;
        let (r, g, b) = (self.r[k] - v[0], self.g[k] - v[1], self.b[k] - v[2]);
        r * r + g * g + b * b
    }
}

/// The LZW table as linked lists of each string's longer ones, so the search can walk them.
struct Lzw {
    b: BitWriter,
    min: u32,
    next: u32,
    size: u32,
    prefix: u32,
    first_child: Box<[u16; MAX_CODES]>,
    next_sibling: Box<[u16; MAX_CODES]>,
    last_index: Box<[u8; MAX_CODES]>,
}

impl Lzw {
    fn new(min: u32, first: u8, pixels: usize, opens_stream: bool) -> Lzw {
        let mut z = Lzw {
            b: BitWriter::new(pixels),
            min,
            next: (1 << min) + 2,
            size: min + 1,
            prefix: first.into(),
            first_child: Box::new([NONE; MAX_CODES]),
            next_sibling: Box::new([NONE; MAX_CODES]),
            last_index: Box::new([0; MAX_CODES]),
        };
        if opens_stream {
            z.b.emit(1 << min, z.size);
        }
        z
    }

    /// The longer string ending in `k`, else the closest one at most `lossy` further from `v` than `k` is.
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
                let lim = (p.dist2(k, v) as f32).sqrt() + lossy;
                limit = (lim * lim) as i32 + 1;
            }
            let d = p.dist2(s, v);
            (limit, found) = std::hint::select_unpredictable(d < limit, (d, ch), (limit, found));
            ch = self.next_sibling[at];
        }
        (found != NONE).then(|| (found.into(), self.last_index[found as usize & (MAX_CODES - 1)]))
    }

    #[inline(always)]
    fn end_string(&mut self, c: u8) {
        self.b.emit(self.prefix, self.size);
        let (at, parent) = (self.next as usize & (MAX_CODES - 1), self.prefix as usize & (MAX_CODES - 1));
        self.last_index[at] = c;
        self.next_sibling[at] = self.first_child[parent];
        self.first_child[parent] = self.next as u16;
        self.next += 1;
        if self.next > 1 << self.size && self.size < 12 {
            self.size += 1;
        }
        if self.next as usize == MAX_CODES {
            self.b.emit(1 << self.min, self.size);
            self.size = self.min + 1;
            self.next = (1 << self.min) + 2;
            self.first_child.fill(NONE);
        }
        self.prefix = c.into();
    }

    /// Ends with a clear code, so the next strip starts from an empty table, or the end code.
    fn finish(mut self, closes_stream: bool) -> Bits {
        self.b.emit(self.prefix, self.size);
        // a GIF decoder adds one more table entry on reading the last string, which may widen the next code
        let wider = self.next == 1 << self.size && self.size < 12;
        self.b.emit((1 << self.min) + closes_stream as u32, self.size + wider as u32);
        self.b.finish()
    }
}

/// `strength` is in sixteenths.
pub fn encode(s: Strip, pal: &[[u8; 3]], lut: &[u8], min: u32, lossy: f32, strength: i32) -> Bits {
    crate::fast!(|| encode_loop(s, pal, lut, min, lossy, strength))
}

#[inline(always)]
fn encode_loop(s: Strip, pal: &[[u8; 3]], lut: &[u8], min: u32, lossy: f32, strength: i32) -> Bits {
    let (w, p) = (s.frame.w, &Pal::new(pal));
    let lut: &Lut = lut.try_into().unwrap();
    let (mut scratch, mut line) = (Scratch::default(), vec![0; w]);
    let mut above = [0; 3].map(|_| vec![0i32; w + 2]);
    let mut below = above.clone();
    let mut z: Option<Lzw> = None;
    let add = |c: u32, err: i32| (c as i32 + ((err * strength + 128) >> 8)).clamp(0, 255);
    for y in s.top.saturating_sub(RUN_IN)..s.bottom {
        s.frame.row(y, &mut scratch, &mut line);
        let [in_r, in_g, in_b] = above.each_ref().map(|e| &e[1..=w]);
        let [out_r, out_g, out_b] = below.each_mut().map(|e| &mut e[..=w]);
        let ([mut right_r, mut right_g, mut right_b], [mut left_r, mut left_g, mut left_b]) = ([0; 3], [0; 3]);
        let [mut down_r, mut down_g, mut down_b] = [0; 3];
        for (x, &px) in line.iter().enumerate() {
            let v = [add(px & 255, in_r[x] + right_r), add(px >> 8 & 255, in_g[x] + right_g), add(px >> 16, in_b[x] + right_b)];
            let mut k = lut[(v[0] as usize & 255) >> 2 << 12 | (v[1] as usize & 255) >> 2 << 6 | (v[2] as usize & 255) >> 2];
            if y >= s.top {
                match &mut z {
                    None => z = Some(Lzw::new(min, k, (s.bottom - s.top) * w, s.top == 0)),
                    Some(z) => match z.nearest_child_within(p, k, v, lossy) {
                        Some((code, near)) => (z.prefix, k) = (code, near),
                        None => z.end_string(k),
                    },
                }
            }
            let i = k as usize;
            let (er, eg, eb) = (v[0] - p.r[i], v[1] - p.g[i], v[2] - p.b[i]);
            (right_r, right_g, right_b) = (7 * er, 7 * eg, 7 * eb);
            (out_r[x], out_g[x], out_b[x]) = (left_r + 3 * er, left_g + 3 * eg, left_b + 3 * eb);
            (left_r, left_g, left_b) = (down_r + 5 * er, down_g + 5 * eg, down_b + 5 * eb);
            (down_r, down_g, down_b) = (er, eg, eb);
        }
        (out_r[w], out_g[w], out_b[w]) = (left_r, left_g, left_b);
        std::mem::swap(&mut above, &mut below);
    }
    z.map_or(Bits::new(vec![], 0), |z| z.finish(s.bottom == s.frame.h))
}
