//! What giffy used Pillow for. Resize, reduce and luma round exactly like Pillow's C code.
use libjpeg_turbo_rs::{PixelFormat, ScalingFactor, decode::pipeline::Decoder};
use std::error::Error;

pub const MAX_PIXELS: usize = 50_000_000;

/// 8-bit pixels with `C` channels, rows packed.
#[derive(Clone)]
pub struct Image<const C: usize> {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Filter {
    Box,
    Lanczos,
}

impl Filter {
    fn support(self) -> f64 {
        if self == Filter::Box { 0.5 } else { 3.0 }
    }

    fn at(self, x: f64) -> f64 {
        let sinc = |x: f64| {
            if x == 0.0 {
                return 1.0;
            }
            let x = x * std::f64::consts::PI;
            x.sin() / x
        };
        match self {
            Filter::Box => (x > -0.5 && x <= 0.5) as u8 as f64,
            Filter::Lanczos if (-3.0..3.0).contains(&x) => sinc(x) * sinc(x / 3.0),
            Filter::Lanczos => 0.0,
        }
    }
}

const PRECISION: u32 = 22;
const HALF: i32 = 1 << (PRECISION - 1);

/// Per output pixel: the first input pixel and the fixed-point weights.
fn weights(from: usize, to: usize, filter: Filter) -> Vec<(usize, Vec<i32>)> {
    let scale = from as f64 / to as f64;
    let filterscale = scale.max(1.0);
    let support = filter.support() * filterscale;
    let ss = 1.0 / filterscale;
    (0..to)
        .map(|xx| {
            let center = (xx as f64 + 0.5) * scale;
            let first = ((center - support + 0.5) as i64).max(0) as usize;
            let past = ((center + support + 0.5) as usize).min(from);
            let k: Vec<f64> = (first..past).map(|x| filter.at((x as f64 - center + 0.5) * ss)).collect();
            let sum: f64 = k.iter().sum();
            let fixed = |v: f64| {
                let v = if sum != 0.0 { v * (1.0 / sum) } else { v } * (1i32 << PRECISION) as f64;
                (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i32
            };
            (first, k.into_iter().map(fixed).collect())
        })
        .collect()
}

fn to_byte(sum: i32) -> u8 {
    (sum >> PRECISION).clamp(0, 255) as u8
}

impl<const C: usize> Image<C> {
    pub fn resize(&self, w: usize, h: usize, filter: Filter) -> Image<C> {
        if (w, h) == (self.w, self.h) {
            return self.clone();
        }
        let wide;
        let mut src = self;
        if w != self.w {
            let ws = weights(self.w, w, filter);
            let mut data = vec![0u8; w * self.h * C];
            for (row, out) in self.data.chunks_exact(self.w * C).zip(data.chunks_exact_mut(w * C)) {
                let row = row.as_chunks::<C>().0;
                for ((first, k), o) in ws.iter().zip(out.as_chunks_mut::<C>().0) {
                    let mut sum = [HALF; C];
                    for (px, &k) in row[*first..][..k.len()].iter().zip(k) {
                        for c in 0..C {
                            sum[c] += px[c] as i32 * k;
                        }
                    }
                    *o = sum.map(to_byte);
                }
            }
            wide = Image { w, h: self.h, data };
            src = &wide;
        }
        if h == src.h {
            return src.clone();
        }
        let mut data = vec![0u8; w * h * C];
        let mut sums = vec![0i32; w * C];
        for ((first, k), out) in weights(src.h, h, filter).iter().zip(data.chunks_exact_mut(w * C)) {
            sums.fill(HALF);
            for (row, &k) in src.data[first * w * C..].chunks_exact(w * C).zip(k) {
                for (s, &p) in sums.iter_mut().zip(row) {
                    *s += p as i32 * k;
                }
            }
            for (o, &s) in out.iter_mut().zip(&sums) {
                *o = to_byte(s);
            }
        }
        Image { w, h, data }
    }

    /// Box average of k x k blocks; the last column and row average what's left.
    pub fn reduce(&self, k: usize) -> Image<C> {
        let (w, h) = (self.w.div_ceil(k), self.h.div_ceil(k));
        let mut data = Vec::with_capacity(w * h * C);
        let mut sums = vec![[0u32; C]; w];
        for rows in self.data.chunks(self.w * C * k) {
            sums.fill([0; C]);
            for row in rows.chunks_exact(self.w * C) {
                for (s, block) in sums.iter_mut().zip(row.as_chunks::<C>().0.chunks(k)) {
                    for px in block {
                        for c in 0..C {
                            s[c] += px[c] as u32;
                        }
                    }
                }
            }
            let tall = rows.len() / (self.w * C);
            for (i, s) in sums.iter().enumerate() {
                let n = (tall * k.min(self.w - i * k)) as u32;
                let mul = ((1u64 << 32) as f64 / (n as f64 * 256.0)) as u32;
                data.extend(s.map(|v| ((v + n / 2).wrapping_mul(mul) >> 24) as u8));
            }
        }
        Image { w, h, data }
    }

    /// left, top, right, bottom
    pub fn crop(&self, [l, t, r, b]: [usize; 4]) -> Image<C> {
        let mut data = Vec::with_capacity((r - l) * (b - t) * C);
        for row in self.data.chunks_exact(self.w * C).take(b).skip(t) {
            data.extend_from_slice(&row[l * C..r * C]);
        }
        Image { w: r - l, h: b - t, data }
    }

    pub fn upright(self, orientation: u8) -> Image<C> {
        if !(2..=8).contains(&orientation) {
            return self;
        }
        let (sw, sh) = (self.w, self.h);
        let (w, h) = if orientation >= 5 { (sh, sw) } else { (sw, sh) };
        let px = self.data.as_chunks::<C>().0;
        let mut data = Vec::with_capacity(self.data.len());
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = match orientation {
                    2 => (sw - 1 - x, y),
                    3 => (sw - 1 - x, sh - 1 - y),
                    4 => (x, sh - 1 - y),
                    5 => (y, x),
                    6 => (y, sh - 1 - x),
                    7 => (sw - 1 - y, sh - 1 - x),
                    _ => (sw - 1 - y, x),
                };
                data.extend_from_slice(&px[sy * sw + sx]);
            }
        }
        Image { w, h, data }
    }
}

impl Image<3> {
    pub fn luma(&self) -> Image<1> {
        let l = |p: &[u8; 3]| (p[0] as u32 * 19595 + p[1] as u32 * 38470 + p[2] as u32 * 7471 + 0x8000) >> 16;
        Image { w: self.w, h: self.h, data: self.data.as_chunks::<3>().0.iter().map(|p| l(p) as u8).collect() }
    }
}

/// A photo's bytes with its size as shown (after EXIF rotation).
pub struct Photo {
    jpeg: Vec<u8>,
    pub orientation: u8,
    pub w: usize,
    pub h: usize,
}

impl Photo {
    pub fn open(path: &std::path::Path) -> Result<Photo, Box<dyn Error + Send + Sync>> {
        let jpeg = std::fs::read(path)?;
        let head = Decoder::new(&jpeg)?;
        let (w, h) = (head.header().width as usize, head.header().height as usize);
        if !(1..=MAX_PIXELS).contains(&(w * h)) {
            return Err(format!("photo is {w}x{h} = {} pixels; allowed 1..{MAX_PIXELS}", w * h).into());
        }
        let orientation = head.exif_orientation().unwrap_or(1);
        let mut photo = Photo { jpeg, orientation, w, h };
        if photo.is_sideways() {
            (photo.w, photo.h) = (h, w);
        }
        Ok(photo)
    }

    pub fn is_sideways(&self) -> bool {
        (5..=8).contains(&self.orientation)
    }

    /// The pixels as stored; decodes at 1/2, 1/4 or 1/8 size when that still covers `at_least` (as shown).
    pub fn decode(&self, at_least: Option<(usize, usize)>) -> Result<Image<3>, Box<dyn Error + Send + Sync>> {
        let shrink = at_least.map_or(1, |(w, h)| (self.w / w).min(self.h / h));
        let denominator = [8, 4, 2].into_iter().find(|&d| shrink >= d as usize).unwrap_or(1);
        let mut d = Decoder::new(&self.jpeg)?;
        d.set_output_format(PixelFormat::Rgb);
        d.set_scale(ScalingFactor::try_new(1, denominator)?);
        let im = d.decode_image()?;
        Ok(Image { w: im.width, h: im.height, data: im.into_vec() })
    }
}
