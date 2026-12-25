use libjpeg_turbo_rs::{PixelFormat, decode::pipeline::Decoder};
use crate::jpeg::{self, Jpeg, Plane};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images as fir};
use std::error::Error;

pub type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub const MAX_PIXELS: usize = 50_000_000;

/// 8-bit pixels with `C` channels, rows packed.
#[derive(Clone)]
pub struct Image<const C: usize> {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

const PRECISION: u32 = 22;
const HALF: i32 = 1 << (PRECISION - 1);

/// Per output pixel: the first input pixel and the fixed-point weights.
fn weights(from: usize, to: usize) -> Vec<(usize, Vec<i32>)> {
    let scale = from as f64 / to as f64;
    let filterscale = scale.max(1.0);
    let support = 0.5 * filterscale;
    let ss = 1.0 / filterscale;
    let inside = |x: f64| (x > -0.5 && x <= 0.5) as u8 as f64;
    (0..to)
        .map(|xx| {
            let center = (xx as f64 + 0.5) * scale;
            let first = ((center - support + 0.5) as i64).max(0) as usize;
            let past = ((center + support + 0.5) as usize).min(from);
            let k: Vec<f64> = (first..past).map(|x| inside((x as f64 - center + 0.5) * ss)).collect();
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
    pub fn resize_box(&self, w: usize, h: usize) -> Image<C> {
        if (w, h) == (self.w, self.h) {
            return self.clone();
        }
        let wide;
        let mut src = self;
        if w != self.w {
            let ws = weights(self.w, w);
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
        for ((first, k), out) in weights(src.h, h).iter().zip(data.chunks_exact_mut(w * C)) {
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

    /// left, top, right, bottom
    pub fn crop(&self, [l, t, r, b]: [usize; 4]) -> Image<C> {
        let mut data = Vec::with_capacity((r - l) * (b - t) * C);
        for row in self.data.chunks_exact(self.w * C).take(b).skip(t) {
            data.extend_from_slice(&row[l * C..r * C]);
        }
        Image { w: r - l, h: b - t, data }
    }
}

impl Plane {
    /// Box average of k x k blocks; the last column and row average what's left.
    pub fn reduce(&self, k: usize) -> Image<1> {
        let (w, h) = (self.w.div_ceil(k), self.h.div_ceil(k));
        let mut data = Vec::with_capacity(w * h);
        let (mut sums, mut down) = (vec![0u32; w], vec![0u32; self.w]);
        for top in (0..self.h).step_by(k) {
            let tall = k.min(self.h - top);
            // down first, so whole rows are added at a time
            down.fill(0);
            for y in top..top + tall {
                down.iter_mut().zip(self.row(y)).for_each(|(d, &v)| *d += v as u32);
            }
            for (s, block) in sums.iter_mut().zip(down.chunks(k)) {
                *s = block.iter().sum();
            }
            for (i, s) in sums.iter().enumerate() {
                let n = (tall * k.min(self.w - i * k)) as u32;
                data.push(((s + n / 2) / n) as u8);
            }
        }
        Image { w, h, data }
    }

    /// left, top, right, bottom
    pub fn crop(&self, [l, t, r, b]: [usize; 4]) -> Image<1> {
        Image { w: r - l, h: b - t, data: (t..b).flat_map(|y| &self.row(y)[l..r]).copied().collect() }
    }

    /// The part of the plane that covers `area` (left, top, right, bottom) of a photo of `full` size, at w x h.
    pub fn resized(&self, area: [usize; 4], full: (usize, usize), w: usize, h: usize) -> Res<Plane> {
        // halved chroma covers exactly half the photo's width, even when its own is rounded up
        let scale = |own: usize, full: usize| if own == full { 1.0 } else { 0.5 };
        let (sx, sy) = (scale(self.w, full.0), scale(self.h, full.1));
        let [l, t, r, b] = area.map(|v| v as f64);
        let from = fir::ImageRef::new(self.stride as u32, self.h as u32, &self.data[..self.stride * self.h], PixelType::U8)?;
        let mut data = vec![0; w * h];
        let mut to = fir::Image::from_slice_u8(w as u32, h as u32, &mut data, PixelType::U8)?;
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3)).crop(l * sx, t * sy, (r - l) * sx, (b - t) * sy);
        Resizer::new().resize(&from, &mut to, &options)?;
        Ok(Plane { w, h, stride: w, data })
    }

    fn upright(self, orientation: u8) -> Plane {
        if !(2..=8).contains(&orientation) {
            return self;
        }
        let (sw, sh) = (self.w, self.h);
        let (w, h) = if orientation >= 5 { (sh, sw) } else { (sw, sh) };
        let mut data = Vec::with_capacity(w * h);
        for y in 0..h {
            // the first pixel's place in the stored plane, and the step to the next
            let (x0, y0, dx, dy) = match orientation {
                2 => (sw - 1, y, -1, 0),
                3 => (sw - 1, sh - 1 - y, -1, 0),
                4 => (0, sh - 1 - y, 1, 0),
                5 => (y, 0, 0, 1),
                6 => (y, sh - 1, 0, -1),
                7 => (sw - 1 - y, sh - 1, 0, -1),
                _ => (sw - 1 - y, 0, 0, 1),
            };
            let (start, step) = ((y0 * self.stride + x0) as isize, dy * self.stride as isize + dx);
            data.extend((0..w as isize).map(|x| self.data[(start + x * step) as usize]));
        }
        Plane { w, h, stride: w, data }
    }
}

/// A photo's bytes with its size as shown (after EXIF rotation).
pub struct Photo {
    bytes: Vec<u8>,
    /// None for the kinds only the library reads, such as progressive ones.
    pub jpeg: Option<Jpeg>,
    orientation: u8,
    pub w: usize,
    pub h: usize,
}

impl Photo {
    pub fn open(path: &std::path::Path) -> Res<Photo> {
        let bytes = std::fs::read(path)?;
        let head = Decoder::new_header_only(&bytes, Default::default())?;
        let (w, h) = (head.header().width as usize, head.header().height as usize);
        if !(1..=MAX_PIXELS).contains(&(w * h)) {
            return Err(format!("photo is {w}x{h} = {} pixels; allowed 1..{MAX_PIXELS}", w * h).into());
        }
        let orientation = head.exif_orientation().unwrap_or(1);
        let (w, h) = if orientation >= 5 { (h, w) } else { (w, h) };
        Ok(Photo { jpeg: jpeg::parse(&bytes), bytes, orientation, w, h })
    }

    pub fn upright(&self, planes: [Plane; 3]) -> [Plane; 3] {
        if self.orientation == 1 {
            return planes;
        }
        // turned, a half-size plane still lines up only if it is exactly half, both ways
        let (w, h) = (planes[0].w, planes[0].h);
        planes.map(|p| {
            let lines_up = (p.w, p.h) == (w, h) || (p.w * 2, p.h * 2) == (w, h);
            (if lines_up { p } else { p.upsampled(w, h) }).upright(self.orientation)
        })
    }

    /// Any JPEG, at full size, by way of RGB.
    pub fn decode_any(&self) -> Res<[Plane; 3]> {
        let mut d = Decoder::new(&self.bytes)?;
        d.set_output_format(PixelFormat::Rgb);
        let im = d.decode_image()?;
        let (w, h) = (im.width, im.height);
        let rgb = im.into_vec();
        let plane = |r: i32, g: i32, b: i32, add: i32| {
            let data = rgb.as_chunks::<3>().0.iter().map(|p| ((p[0] as i32 * r + p[1] as i32 * g + p[2] as i32 * b + add) >> 16).clamp(0, 255) as u8).collect();
            Plane { w, h, stride: w, data }
        };
        let middle = (128 << 16) + 32767;
        Ok([plane(19595, 38470, 7471, 32768), plane(-11059, -21709, 32768, middle), plane(32768, -27439, -5329, middle)])
    }
}
