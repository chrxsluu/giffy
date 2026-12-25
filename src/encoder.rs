//! Dithering and LZW for many strips at once: each pixel waits for the one before it, so a core
//! is only kept busy by working on `L` strips side by side.
use crate::core::Bits;
use crate::frame::{Frame, Scratch};
#[cfg(target_arch = "aarch64")]
use std::hint::select_unpredictable as sel;

/// Groups of 8 strips per core. 16 strips keep a core busier, but their tables need a big cache: on
/// an M2 that's a gain, on an Intel N150 it's a loss.
pub const G: usize = if cfg!(target_vendor = "apple") { 2 } else { 1 };
pub const L: usize = 8 * G;
pub const H: u32 = 14;
pub const MAX: u32 = 4096;
/// Matches no key: 4095 is made and cleared at once, so it never starts a string.
pub const EMPTY: u32 = u32::MAX;
/// Rows dithered above a strip and thrown away, so its first row gets the error it would have got.
pub const RUN_IN: usize = 4;
pub type V = [i16; 8];
/// key (code of the string so far, next colour) << 12 | code of the longer string. A string whose
/// slot is taken isn't kept: that costs a little size, never correctness. The oldest are the most used.
pub type Table = [u32; 1 << H];
/// Per 6-6-6 colour cell, 4 palette indexes as bytes.
pub type Choices = [u32; 1 << 18];
/// The colour choices are built in this many independent slices.
pub const SLICES: usize = 64;

/// One slice of the choices per colour cell: up to 4 palette indexes at most `lossy` further
/// away than the nearest, which comes first and fills up unused places.
pub fn choices(pal: &[[u8; 3]], lossy: f32, slice: usize) -> Vec<u32> {
    crate::fast!(|| choices_loop(pal, lossy, slice))
}

#[inline(always)]
fn choices_loop(pal: &[[u8; 3]], lossy: f32, slice: usize) -> Vec<u32> {
    let centre = |i: usize| i as i32 * 4 + 2;
    let channel: [[i32; 256]; 3] = std::array::from_fn(|c| std::array::from_fn(|i| pal.get(i).map_or(1 << 12, |p| p[c] as i32)));
    // squared distance from each colour to the nearest and farthest of the cells lo..=hi
    let reach = |c: usize, lo: i32, hi: i32| -> [[i32; 256]; 2] {
        let c = &channel[c];
        let near = std::array::from_fn(|i| (lo - c[i]).max(c[i] - hi).max(0).pow(2));
        [near, std::array::from_fn(|i| (c[i] - lo).max(hi - c[i]).pow(2))]
    };
    let [near_r, far_r] = reach(0, centre(slice), centre(slice));
    let block = |c| -> [_; 16] { std::array::from_fn(|i| reach(c, centre(i * 4), centre(i * 4 + 3))) };
    let (green, blue) = (block(1), block(2));
    let mut out = vec![0; 4096];
    for (g4, [near_g, far_g]) in green.iter().enumerate() {
        for (b4, [near_b, far_b]) in blue.iter().enumerate() {
            // only colours that could be a choice somewhere in this block of 1 x 4 x 4 cells
            let near: [i32; 256] = std::array::from_fn(|i| near_r[i] + near_g[i] + near_b[i]);
            let far: [i32; 256] = std::array::from_fn(|i| far_r[i] + far_g[i] + far_b[i]);
            let bound = far.iter().fold(i32::MAX, |a, &b| a.min(b));
            let limit = ((bound as f32).sqrt() + lossy).powi(2) as i32 + 1;
            // distance << 8 | index, nearest first
            let mut best = [[u32::MAX; 16]; 4];
            for i in (0..pal.len()).filter(|&i| near[i] <= limit) {
                let to =
                    |c: usize, i4: usize| -> [i32; 4] { std::array::from_fn(|s| (centre(i4 * 4 + s) - channel[c][i]).pow(2)) };
                let (g, b) = (to(1, g4), to(2, b4));
                let mut x: [u32; 16] =
                    std::array::from_fn(|cell| ((near_r[i] + g[cell >> 2] + b[cell & 3]) as u32) << 8 | i as u32);
                for best in &mut best {
                    for (b, x) in best.iter_mut().zip(&mut x) {
                        (*b, *x) = ((*b).min(*x), (*b).max(*x));
                    }
                }
            }
            for cell in 0..16 {
                let limit = (((best[0][cell] >> 8) as f32).sqrt() + lossy).powi(2);
                let pick = |b: [u32; 16]| if (b[cell] >> 8) as f32 <= limit { b[cell] as u8 } else { best[0][cell] as u8 };
                out[(g4 * 4 + (cell >> 2)) << 6 | (b4 * 4 + (cell & 3))] = u32::from_le_bytes(best.map(pick));
            }
        }
    }
    out
}

/// Similar colours side by side: halved along the widest channel until 16 or fewer are left.
pub fn by_likeness(pal: &mut [[u8; 3]]) {
    if pal.len() <= 1 {
        return;
    }
    let spread = |c: usize| {
        let v = pal.iter().map(|p| p[c]);
        v.clone().max().unwrap() - v.min().unwrap()
    };
    let widest = (0..3).max_by_key(|&c| spread(c)).unwrap();
    pal.sort_unstable_by_key(|p| (p[widest], *p));
    let half = (pal.len() / 2).next_multiple_of(16).min(pal.len());
    if half == pal.len() {
        return;
    }
    let (a, b) = pal.split_at_mut(half);
    by_likeness(a);
    by_likeness(b);
}

#[derive(Clone, Copy)]
pub struct Strip<'a> {
    pub frame: &'a Frame,
    pub top: usize,
    pub bottom: usize,
}

pub struct Lanes {
    pub tables: Vec<Table>,
    pub codes: [Vec<u16>; L],
    pub count: [usize; L],
    pub prefix: [u32; L],
    pub next: [u32; L],
}

/// `strips` holds at most `L`, all of one width. `strength` is in sixteenths and even.
pub fn encode(strips: &[Strip], pal: &[[u8; 3]], choices: &Choices, min: u32, strength: i16) -> Vec<Bits> {
    let w = strips[0].frame.w;
    let rows = strips.iter().map(|s| s.bottom - s.top.saturating_sub(RUN_IN)).max().unwrap_or(0);
    let mut colour = [0u32; 256];
    for (o, c) in colour.iter_mut().zip(pal) {
        *o = u32::from_le_bytes([c[0], c[1], c[2], 0]);
    }
    let clear = 1u32 << min;
    let mut z = Lanes {
        tables: vec![[EMPTY; 1 << H]; L],
        codes: std::array::from_fn(|_| vec![0; rows * w + 1]),
        count: [0; L],
        // the clear code stands for "nothing yet"
        prefix: [clear; L],
        next: [clear + 1; L],
    };
    let mut err = vec![[[[0i16; 8]; G]; 3]; w + 2];
    let mut lines = vec![vec![0u32; w]; L];
    let mut scratch = Scratch::default();
    for r in 0..rows {
        // rows are counted from the bottom, so all lanes end together; spare lanes repeat the first
        for l in 0..L {
            let s = strips.get(l).unwrap_or(&strips[0]);
            let y = (s.bottom + r) as isize - rows as isize;
            let start = s.top.saturating_sub(RUN_IN);
            if y == start as isize {
                // whatever a shorter strip did while it waited for the tallest must not show
                err.iter_mut().flatten().for_each(|e| e[l / 8][l % 8] = 0);
            }
            if y == start as isize || y == s.top as isize {
                z.tables[l].fill(EMPTY);
                (z.count[l], z.prefix[l], z.next[l]) = (0, clear, clear + 1);
            }
            if l < strips.len() {
                s.frame.row(y.max(0) as usize, &mut scratch, &mut lines[l]);
            }
        }
        row(&lines, &mut err, choices, &colour, &mut z, clear, strength / 2);
    }
    strips
        .iter()
        .enumerate()
        .map(|(l, s)| {
            z.codes[l][z.count[l]] = z.prefix[l] as u16;
            pack(&z.codes[l][1..=z.count[l]], min, s.top == 0, s.bottom == s.frame.h)
        })
        .collect()
}

fn row(
    lines: &[Vec<u32>],
    err: &mut [[[V; G]; 3]],
    choices: &Choices,
    colour: &[u32; 256],
    z: &mut Lanes,
    clear: u32,
    half: i16,
) {
    let w = err.len() - 2;
    assert!(lines.len() == L && lines.iter().all(|l| l.len() == w) && z.tables.len() == L);
    assert!((0..L).all(|l| z.count[l] + w <= z.codes[l].len()));
    // every pointer in these stays inside: x < w, and each lane writes at most one code per pixel
    #[cfg(target_arch = "aarch64")]
    {
        let rows = std::array::from_fn(|l| lines[l].as_ptr());
        let tables = z.tables.as_mut_slice().try_into().unwrap();
        unsafe {
            neon_row(&rows, w, err, choices, colour, tables, &mut z.codes, &mut z.count, &mut z.prefix, &mut z.next, clear, half)
        };
    }
    #[cfg(target_arch = "x86_64")]
    if crate::avx2::is_here() {
        return unsafe { crate::avx2::row(lines, err, choices, colour, z, clear, half) };
    }
    #[cfg(not(target_arch = "aarch64"))]
    portable_row(lines, err, choices, colour, z, clear, half);
}

#[cfg(any(test, not(target_arch = "aarch64")))]
fn slot(key: u32) -> usize {
    ((key >> 4).wrapping_mul(2654435761) >> (32 - H) & !15 | key & 15) as usize
}

#[cfg(any(test, not(target_arch = "aarch64")))]
fn portable_row(
    lines: &[Vec<u32>],
    err: &mut [[[V; G]; 3]],
    choices: &Choices,
    colour: &[u32; 256],
    z: &mut Lanes,
    clear: u32,
    half: i16,
) {
    let w = err.len() - 2;
    let lines: [&[u32]; L] = std::array::from_fn(|l| &lines[l][..w]);
    let [mut right, mut left, mut below] = [[[[0i16; 8]; 3]; G]; 3];
    let channel = |px: &[u32; 8], c: usize| -> V { px.map(|p| (p >> (8 * c) & 255) as i16) };
    for x in 0..w {
        for g in 0..G {
            let px: [u32; 8] = std::array::from_fn(|i| lines[8 * g + i][x]);
            let mut v = [[0i16; 8]; 3];
            for c in 0..3 {
                let (p, e) = (channel(&px, c), &err[x + 1][c][g]);
                for i in 0..8 {
                    v[c][i] = (p[i] + (((e[i] + right[g][c][i]) * half + 64) >> 7)).clamp(0, 255);
                }
            }
            let mut got = [0u32; 8];
            for i in 0..8 {
                let l = 8 * g + i;
                let near = choices[(v[0][i] as usize >> 2) << 12 | (v[1][i] as usize >> 2) << 6 | v[2][i] as usize >> 2];
                let table = &mut z.tables[l];
                let key = |j: usize| z.prefix[l] << 8 | near >> (8 * j) & 255;
                let (first, nearest) = (slot(key(0)), key(0));
                let hit = (0..4).map(|j| (key(j), table[slot(key(j))])).find(|(key, e)| e >> 12 == *key);
                z.codes[l][z.count[l]] = z.prefix[l] as u16;
                let (code, index) = match hit {
                    Some((key, e)) => (e & 4095, key & 255),
                    None => {
                        if table[first] == EMPTY {
                            table[first] = nearest << 12 | z.next[l];
                        }
                        z.count[l] += 1;
                        z.next[l] += 1;
                        (nearest & 255, nearest & 255)
                    }
                };
                z.prefix[l] = code;
                got[i] = colour[index as usize];
                if z.next[l] == MAX {
                    z.next[l] = clear + 2;
                    table.fill(EMPTY);
                }
            }
            for c in 0..3 {
                let p = channel(&got, c);
                for i in 0..8 {
                    let e = v[c][i] - p[i];
                    right[g][c][i] = 7 * e;
                    err[x][c][g][i] = left[g][c][i] + 3 * e;
                    left[g][c][i] = below[g][c][i] + 5 * e;
                    below[g][c][i] = e;
                }
            }
        }
    }
    for g in 0..G {
        for c in 0..3 {
            err[w][c][g] = left[g][c];
        }
    }
}

/// The codes of one strip as bits: a clear code whenever the table is full, and one (or the end code) at the end.
fn pack(codes: &[u16], min: u32, first: bool, last: bool) -> Bits {
    let clear = 1u64 << min;
    let mut out = vec![0u8; codes.len() * 3 / 2 + codes.len() / 1000 + 32];
    let (mut acc, mut n, mut pos) = (0u64, 0u32, 0usize);
    let mut put = |v: u64, size: u32| {
        acc |= v << n;
        n += size;
        out[pos..pos + 8].copy_from_slice(&acc.to_le_bytes());
        pos += (n >> 3) as usize;
        acc >>= n & !7;
        n &= 7;
    };
    if first {
        put(clear, min + 1);
    }
    let per_table = 4096 - (clear as usize + 2);
    let mut end = min + 1;
    for table in codes.chunks(per_table) {
        let (mut size, mut next, mut rest) = (min + 1, clear as usize + 2, table);
        while !rest.is_empty() {
            // the code that makes entry 1 << size is the last one this short
            let fits = if size < 12 { (1 << size) + 1 - next } else { usize::MAX };
            let (now, later) = rest.split_at(fits.min(rest.len()));
            for &c in now {
                put(c as u64, size);
            }
            next += now.len();
            if next > 1 << size && size < 12 {
                size += 1;
            }
            rest = later;
        }
        end = size;
        if table.len() == per_table {
            put(clear, 12);
            end = min + 1;
        }
    }
    // the string still open at the end was written as a code but made no entry, and the decoder is one behind
    put(clear + last as u64, end);
    out.truncate(pos + 1);
    Bits::new(out, pos * 8 + n as usize)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
#[cfg(target_arch = "aarch64")]
unsafe fn neon_row(
    row: &[*const u32; L],
    w: usize,
    err: &mut [[[V; G]; 3]],
    lut: &Choices,
    colour: &[u32; 256],
    tabs: &mut [Table; L],
    codes: &mut [Vec<u16>; L],
    count: &mut [usize; L],
    prefix: &mut [u32; L],
    next: &mut [u32; L],
    clear: u32,
    half: i16,
) {
    use std::arch::aarch64::*;
    unsafe {
        let mut at: [*mut u16; L] = std::array::from_fn(|l| codes[l].as_mut_ptr().add(count[l]));
        let tab: [*mut u32; L] = std::array::from_fn(|l| tabs[l].as_mut_ptr());
        let low = vdupq_n_u16(255);
        let split = |a: uint32x4_t, b: uint32x4_t| {
            let (a, b) = (vreinterpretq_u8_u32(a), vreinterpretq_u8_u32(b));
            let (rb, g) = (vreinterpretq_u16_u8(vuzp1q_u8(a, b)), vreinterpretq_u16_u8(vuzp2q_u8(a, b)));
            [vandq_u16(rb, low), vandq_u16(g, low), vshrq_n_u16::<8>(rb)].map(|v| vreinterpretq_s16_u16(v))
        };
        macro_rules! gather {
            ($g:expr, $f:expr) => {{
                let f = $f;
                let g = 8 * $g;
                let mut a = vld1q_dup_u32(f(g));
                a = vld1q_lane_u32::<1>(f(g + 1), a);
                a = vld1q_lane_u32::<2>(f(g + 2), a);
                a = vld1q_lane_u32::<3>(f(g + 3), a);
                let mut b = vld1q_dup_u32(f(g + 4));
                b = vld1q_lane_u32::<1>(f(g + 5), b);
                b = vld1q_lane_u32::<2>(f(g + 6), b);
                b = vld1q_lane_u32::<3>(f(g + 7), b);
                split(a, b)
            }};
        }
        let zero = vdupq_n_s16(0);
        let [mut right, mut left, mut below] = [[[zero; 3]; G]; 3];
        let e = err.as_mut_ptr().cast::<i16>();
        let hash = vdupq_n_u32(2654435761);
        let places = vshlq_n_u32::<12>(vld1q_u32([0u32, 1, 2, 3].as_ptr()));
        for x in 0..w {
            for g in 0..G {
                let px = gather!(g, |l: usize| row[l].add(x));
                let v: [int16x8_t; 3] = std::array::from_fn(|c| {
                    let a = vaddq_s16(vld1q_s16(e.add((x + 1) * 3 * L + c * L + 8 * g)), right[g][c]);
                    vreinterpretq_s16_u16(vmovl_u8(vqmovun_s16(vrsraq_n_s16::<7>(px[c], vmulq_n_s16(a, half)))))
                });
                let u = v.map(|v| vreinterpretq_u16_s16(v));
                // 18 bits don't fit a 16-bit lane: the low 12, then red's 6
                let gb = vorrq_u16(vshlq_n_u16::<4>(vbicq_u16(u[1], vdupq_n_u16(3))), vshrq_n_u16::<2>(u[2]));
                let r = vshrq_n_u16::<2>(u[0]);
                let mut cells = [0u32; 8];
                vst1q_u32(cells.as_mut_ptr(), vorrq_u32(vmovl_u16(vget_low_u16(gb)), vshll_n_u16::<12>(vget_low_u16(r))));
                vst1q_u32(cells.as_mut_ptr().add(4), vorrq_u32(vmovl_high_u16(gb), vshll_high_n_u16::<12>(r)));
                let mut got = [std::ptr::null::<u32>(); 8];
                for i in 0..8 {
                    let l = 8 * g + i;
                    let near = *lut.get_unchecked(cells[i] as usize);
                    let t = tab[l];
                    let cand = vmovl_u16(vget_low_u16(vmovl_u8(vcreate_u8(near as u64))));
                    let key = vorrq_u32(cand, vdupq_n_u32(prefix[l] << 8));
                    let line = vshrq_n_u32::<{ 32 - H as i32 }>(vmulq_u32(vshrq_n_u32::<4>(key), hash));
                    let h = vreinterpretq_u64_u32(vbslq_u32(vdupq_n_u32(15), key, line));
                    let (h0, h1) = (vgetq_lane_u64::<0>(h), vgetq_lane_u64::<1>(h));
                    let slots =
                        [h0 as u32 as usize, (h0 >> 32) as usize, h1 as u32 as usize, (h1 >> 32) as usize].map(|s| t.add(s));
                    let old = *slots[0];
                    let mut e4 = vld1q_dup_u32(slots[0]);
                    e4 = vld1q_lane_u32::<1>(slots[1], e4);
                    e4 = vld1q_lane_u32::<2>(slots[2], e4);
                    e4 = vld1q_lane_u32::<3>(slots[3], e4);
                    let same = vceqq_u32(vshrq_n_u32::<12>(e4), key);
                    // place among the choices << 12 | code of the longer string; all ones when it isn't there
                    let best = vminvq_u32(vornq_u32(vorrq_u32(places, vandq_u32(e4, vdupq_n_u32(4095))), same));
                    let hit = best != u32::MAX;
                    let sym = near >> (8 * (best >> 12 & 3)) & 255;
                    let n = next[l];
                    let k0 = near & 255;
                    *slots[0] = sel(hit | (old != EMPTY), old, (prefix[l] << 8 | k0) << 12 | n);
                    *at[l] = prefix[l] as u16;
                    at[l] = at[l].add(!hit as usize);
                    prefix[l] = sel(hit, best & 4095, k0);
                    got[i] = colour.as_ptr().add(sel(hit, sym, k0) as usize);
                    next[l] = n + !hit as u32;
                    if next[l] == MAX {
                        next[l] = clear + 2;
                        (*t.cast::<Table>()).fill(EMPTY);
                    }
                }
                let p = gather!(0, |l: usize| got[l]);
                for c in 0..3 {
                    let d = vsubq_s16(v[c], p[c]);
                    right[g][c] = vsubq_s16(vshlq_n_s16::<3>(d), d);
                    vst1q_s16(e.add(x * 3 * L + c * L + 8 * g), vmlaq_n_s16(left[g][c], d, 3));
                    left[g][c] = vmlaq_n_s16(below[g][c], d, 5);
                    below[g][c] = d;
                }
            }
        }
        for (g, left) in left.iter().enumerate() {
            for (c, left) in left.iter().enumerate() {
                vst1q_s16(e.add(w * 3 * L + c * L + 8 * g), *left);
            }
        }
        for l in 0..L {
            count[l] = at[l].offset_from(codes[l].as_ptr()) as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_comes_out_the_same_whatever_shares_its_core() {
        let mut seed = 3u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        let (w, h) = (90, 203);
        let data: Vec<u8> = (0..w * h * 3).map(|i| (i / 3 % w) as u8 * 2 + random() % 32).collect();
        let frame = Frame::new(crate::frame::Planes::from_rgb(w, h, &data));
        let mut pal: Vec<[u8; 3]> = (0..256).map(|i| [i as u8, i as u8, (i as u8).wrapping_mul(3)]).collect();
        by_likeness(&mut pal);
        let near: Vec<u32> = (0..SLICES).flat_map(|i| choices(&pal, 5.0, i)).collect();
        let near: &Choices = near[..].try_into().unwrap();
        // 8 strips of 25 or 26 rows
        let strips: Vec<Strip> = (0..8).map(|i| Strip { frame: &frame, top: h * i / 8, bottom: h * (i + 1) / 8 }).collect();
        let together = encode(&strips, &pal, near, 8, 14);
        for (strip, together) in strips.chunks(1).zip(together) {
            assert!(encode(strip, &pal, near, 8, 14)[0] == together);
        }
    }

    #[test]
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    fn portable_and_simd_rows_agree() {
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let w = 500;
        let mut pal: Vec<[u8; 3]> = (0..256).map(|_| [random() as u8, random() as u8, random() as u8]).collect();
        by_likeness(&mut pal);
        let near: Vec<u32> = (0..SLICES).flat_map(|i| choices(&pal, 20.0, i)).collect();
        let near: &Choices = near[..].try_into().unwrap();
        let mut colour = [0u32; 256];
        colour.iter_mut().zip(&pal).for_each(|(o, c)| *o = u32::from_le_bytes([c[0], c[1], c[2], 0]));
        let lanes = || Lanes {
            tables: vec![[EMPTY; 1 << H]; L],
            codes: std::array::from_fn(|_| vec![0; 160 * w + 1]),
            count: [0; L],
            prefix: [256; L],
            next: [257; L],
        };
        let (mut a, mut b) = (lanes(), lanes());
        let mut err_a = vec![[[[0i16; 8]; G]; 3]; w + 2];
        let mut err_b = err_a.clone();
        for _ in 0..160 {
            let lines: Vec<Vec<u32>> = (0..L).map(|_| (0..w).map(|_| random() & 0x3F3F3F).collect()).collect();
            row(&lines, &mut err_a, near, &colour, &mut a, 256, 7);
            portable_row(&lines, &mut err_b, near, &colour, &mut b, 256, 7);
        }
        assert!(a.count.iter().all(|&n| n > 4096), "tables must fill up at least once");
        assert_eq!((a.count, a.prefix, a.next), (b.count, b.prefix, b.next));
        assert!((0..L).all(|l| a.codes[l][..a.count[l]] == b.codes[l][..b.count[l]]));
        assert!(err_a[1..=w] == err_b[1..=w]);
    }
}
