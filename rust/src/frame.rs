use crate::image::Image;
use crate::jpeg::Plane;

/// A photo ready to encode: still the JPEG's own planes, plus the crop and the evening gains.
pub struct Frame {
    pub planes: [Plane; 3],
    pub left: usize,
    pub top: usize,
    pub w: usize,
    pub h: usize,
    pub gains: [f64; 3],
}

impl Plane {
    pub fn row(&self, y: usize) -> &[u8] {
        &self.data[y * self.stride..][..self.w]
    }

    /// Halved chroma at the photo's full w x h.
    pub fn upsampled(&self, w: usize, h: usize) -> Plane {
        let stride = w + 1;
        let (mut data, mut sums) = (vec![0; stride * h], Vec::new());
        for (y, out) in data.chunks_exact_mut(stride).enumerate() {
            upsampled_row(self, y, w, h, &mut sums, out);
        }
        Plane { w, h, stride, data }
    }

    pub fn packed(&self) -> Image<1> {
        Image { w: self.w, h: self.h, data: (0..self.h).flat_map(|y| self.row(y)).copied().collect() }
    }
}

impl From<Image<1>> for Plane {
    fn from(im: Image<1>) -> Plane {
        Plane { w: im.w, h: im.h, stride: im.w, data: im.data }
    }
}

/// Work space for `Frame::row`.
#[derive(Default)]
pub struct Scratch {
    chroma: [Vec<u8>; 2],
    sums: Vec<u16>,
}

impl Frame {
    pub fn new(planes: [Plane; 3]) -> Frame {
        let (w, h) = (planes[0].w, planes[0].h);
        Frame { planes, left: 0, top: 0, w, h, gains: [1.0; 3] }
    }

    /// Row `y` of the cropped, evened photo as 0x00BBGGRR.
    pub fn row(&self, y: usize, scratch: &mut Scratch, out: &mut [u32]) {
        let y = y + self.top;
        let full = self.planes[0].w;
        let Scratch { chroma, sums } = scratch;
        for (to, p) in chroma.iter_mut().zip(&self.planes[1..]) {
            to.resize(full + 1, 0);
            upsampled_row(p, y, full, self.planes[0].h, sums, to);
        }
        let range = self.left..self.left + self.w;
        let (l, cb, cr) = (&self.planes[0].row(y)[range.clone()], &chroma[0][range.clone()], &chroma[1][range]);
        // libjpeg's fixed-point colour conversion
        let even = self.gains.map(|g| (g * 65536.0).round() as i32);
        let gain = |v: i32, g: i32| ((v.clamp(0, 255) * g + 32768) >> 16).min(255) as u32;
        for (((o, &l), &cb), &cr) in out[..self.w].iter_mut().zip(l).zip(cb).zip(cr) {
            let (l, cb, cr) = (l as i32, cb as i32 - 128, cr as i32 - 128);
            let r = gain(l + ((91881 * cr + 32768) >> 16), even[0]);
            let g = gain(l + ((-22554 * cb - 46802 * cr + 32768) >> 16), even[1]);
            let b = gain(l + ((116130 * cb + 32768) >> 16), even[2]);
            *o = r | g << 8 | b << 16;
        }
    }

    pub fn rgb(&self) -> Vec<u8> {
        let (mut s, mut row) = (Scratch::default(), vec![0; self.w]);
        let mut out = Vec::with_capacity(self.w * self.h * 3);
        for y in 0..self.h {
            self.row(y, &mut s, &mut row);
            out.extend(row.iter().flat_map(|p| [*p as u8, (*p >> 8) as u8, (*p >> 16) as u8]));
        }
        out
    }
}

/// libjpeg's smooth chroma upsampling: each pixel is 3/4 the nearer sample, 1/4 the farther, both ways.
fn upsampled_row(p: &Plane, y: usize, w: usize, h: usize, sums: &mut Vec<u16>, out: &mut [u8]) {
    if p.w == w {
        let row = if p.h == h { y } else { y / 2 };
        out[..w].copy_from_slice(p.row(row));
        return;
    }
    let halved = p.h != h;
    let near = p.row(if halved { y / 2 } else { y });
    let far = p.row(match halved {
        false => y,
        true if y % 2 == 1 => (y / 2 + 1).min(p.h - 1),
        true => (y / 2).saturating_sub(1),
    });
    sums.clear();
    // the edge samples stand in for the ones beyond
    let sum = |(&n, &f): (&u8, &u8)| 3 * n as u16 + f as u16;
    sums.extend(near.iter().zip(far).map(sum));
    let n = sums.len();
    let first = (sums[0] * 4 + 8) >> 4;
    let last = (sums[n - 1] * 4 + 7) >> 4;
    for ((o, &a), &b) in out[1..].as_chunks_mut::<2>().0.iter_mut().zip(&sums[..n - 1]).zip(&sums[1..]) {
        *o = [((3 * a + b + 7) >> 4) as u8, ((3 * b + a + 8) >> 4) as u8];
    }
    out[0] = first as u8;
    if 2 * n - 1 < out.len() {
        out[2 * n - 1] = last as u8;
    }
}
