use crate::error::{Error, Res};
use crate::frame::Planes;
use crate::jpeg::{self, Jpeg, Plane};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images as fir};
use libjpeg_turbo_rs::{PixelFormat, ScalingFactor, decode::pipeline::Decoder};
use std::borrow::Cow;
use std::path::PathBuf;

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
        let from = fir::ImageRef::new(self.stride as u32, self.h as u32, &self.data[..self.stride * self.h], PixelType::U8)
            .map_err(|e| e.to_string())?;
        let mut data = vec![0; w * h];
        let mut to = fir::Image::from_slice_u8(w as u32, h as u32, &mut data, PixelType::U8).map_err(|e| e.to_string())?;
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3)).crop(
            l * sx,
            t * sy,
            (r - l) * sx,
            (b - t) * sy,
        );
        Resizer::new().resize(&from, &mut to, &options).map_err(|e| e.to_string())?;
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

impl Planes {
    pub fn upright(self, orientation: u8) -> Planes {
        if orientation == 1 {
            return self;
        }
        // turned, a half-size plane still lines up only if it is exactly half, both ways
        let (w, h) = (self.of[0].w, self.of[0].h);
        let turned = self.of.map(|p| {
            let lines_up = (p.w, p.h) == (w, h) || (p.w * 2, p.h * 2) == (w, h);
            (if lines_up { p } else { p.upsampled(w, h) }).upright(orientation)
        });
        Planes { of: turned, rgb: self.rgb }
    }
}

impl Image<3> {
    pub fn luma(&self) -> Image<1> {
        let weigh = |p: &[u8; 3]| ((p[0] as u32 * 19595 + p[1] as u32 * 38470 + p[2] as u32 * 7471 + 32768) >> 16) as u8;
        Image { w: self.w, h: self.h, data: self.data.as_chunks::<3>().0.iter().map(weigh).collect() }
    }
}

/// Where a photo comes from.
pub enum Source {
    /// A JPEG or PNG file.
    File(PathBuf),
    /// The contents of a JPEG or PNG file.
    Bytes(Vec<u8>),
    /// Packed RGB pixels, with the EXIF orientation they still need (1 = upright).
    Rgb { w: usize, h: usize, data: Vec<u8>, orientation: u8 },
}

enum Stored<'a> {
    /// With its parsed form, except for the kinds only the library reads, such as progressive ones.
    Jpeg(Cow<'a, [u8]>, Option<Box<Jpeg>>),
    Rgb(Planes),
}

/// A photo, with its size as shown (after EXIF rotation).
pub struct Photo<'a> {
    stored: Stored<'a>,
    pub orientation: u8,
    pub w: usize,
    pub h: usize,
}

fn check_size(w: usize, h: usize) -> Res<()> {
    match w.checked_mul(h) {
        Some(1..=MAX_PIXELS) => Ok(()),
        _ => Err(format!("photo is {w}x{h} pixels; allowed 1..{MAX_PIXELS} in all").into()),
    }
}

/// The orientation tag of an EXIF block.
fn orientation(tiff: &[u8]) -> Option<u8> {
    let little = tiff.starts_with(b"II");
    let number = |at: usize, len: usize| {
        let bytes = tiff.get(at..at.checked_add(len)?)?;
        let join = |n: usize, b: &u8| n << 8 | *b as usize;
        Some(if little { bytes.iter().rev().fold(0, join) } else { bytes.iter().fold(0, join) })
    };
    let tags = number(4, 4)?;
    let tag = (0..number(tags, 2)?).map(|i| tags + 2 + 12 * i).find(|&at| number(at, 2) == Some(0x0112))?;
    number(tag + 8, 2)?.try_into().ok()
}

impl<'a> Photo<'a> {
    pub fn open(source: &'a Source) -> Res<Photo<'a>> {
        let (bytes, name) = match source {
            Source::File(path) => {
                let bytes = std::fs::read(path).map_err(|e| Error::Io(path.clone(), e))?;
                (Cow::Owned(bytes), format!("{}: ", path.display()))
            }
            Source::Bytes(bytes) => (Cow::Borrowed(&bytes[..]), String::new()),
            Source::Rgb { w, h, data, orientation } => {
                check_size(*w, *h)?;
                if data.len() != w * h * 3 {
                    return Err("a photo's pixels don't fit its size".into());
                }
                return Ok(Photo::new(Stored::Rgb(Planes::from_rgb(*w, *h, data)), *orientation, *w, *h));
            }
        };
        let bad = |e: &dyn std::fmt::Display| Error::Photo(format!("{name}{e}"));
        if bytes.starts_with(b"\x89PNG") {
            let mut d = png::Decoder::new(std::io::Cursor::new(&bytes));
            d.set_transformations(png::Transformations::normalize_to_color8());
            let mut png = d.read_info().map_err(|e| bad(&e))?;
            let (w, h) = (png.info().width as usize, png.info().height as usize);
            check_size(w, h)?;
            let mut data = vec![0; png.output_buffer_size().ok_or_else(|| bad(&"too big"))?];
            let frame = png.next_frame(&mut data).map_err(|e| bad(&e))?;
            // the orientation may come after the pixels; damage that far on doesn't matter
            let _ = png.finish();
            let turned = png.info().exif_metadata.as_ref().and_then(|e| orientation(e)).unwrap_or(1);
            let planes = Planes::from_channels(w, h, frame.color_type.samples(), &data[..frame.buffer_size()]);
            return Ok(Photo::new(Stored::Rgb(planes), turned, w, h));
        }
        if !bytes.starts_with(b"\xff\xd8") {
            return Err(bad(&"not a JPEG or PNG photo"));
        }
        let head = Decoder::new_header_only(&bytes, Default::default()).map_err(|e| bad(&e))?;
        let (w, h) = (head.header().width as usize, head.header().height as usize);
        check_size(w, h)?;
        let turned = head.exif_orientation().unwrap_or(1);
        // a forged file can state two sizes, and only this one was checked
        let parsed = jpeg::parse(&bytes).filter(|j| (j.w, j.h) == (w, h)).map(Box::new);
        Ok(Photo::new(Stored::Jpeg(bytes, parsed), turned, w, h))
    }

    fn new(stored: Stored<'a>, orientation: u8, w: usize, h: usize) -> Photo<'a> {
        let (w, h) = if (5..=8).contains(&orientation) { (h, w) } else { (w, h) };
        Photo { stored, orientation, w, h }
    }

    pub fn is_pixels(&self) -> bool {
        matches!(self.stored, Stored::Rgb(_))
    }

    pub fn jpeg(&self) -> Option<&Jpeg> {
        match &self.stored {
            Stored::Jpeg(_, jpeg) => jpeg.as_deref(),
            Stored::Rgb(_) => None,
        }
    }

    /// The pixels of a photo `jpeg()` can't give, at 1/`shrink` size if its kind allows.
    pub fn decode(self, shrink: u32) -> Res<Planes> {
        let bytes = match self.stored {
            Stored::Rgb(planes) => return Ok(planes),
            Stored::Jpeg(bytes, _) => bytes,
        };
        let decode = || {
            let mut d = Decoder::new(&bytes)?;
            d.set_output_format(PixelFormat::Rgb);
            d.set_scale(ScalingFactor::try_new(1, shrink)?);
            d.decode_image()
        };
        let im = decode().map_err(|e| Error::Photo(format!("not a readable JPEG: {e}")))?;
        let (w, h) = (im.width, im.height);
        Ok(Planes::from_rgb(w, h, &im.into_vec()))
    }
}
