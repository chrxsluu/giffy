use crate::align::{ANALYSIS_WIDTH, Alignment, crop_boxes, find, gains, refine, round, scaled_height};
use crate::core::{self, Bits, Pal};
use crate::crowded;
use crate::encoder::{self, Choices, Strip};
use crate::frame::Frame;
use crate::image::{Image, Photo, Res};
use crate::jpeg::{Blocks, Plane};
use rayon::prelude::*;
use std::path::PathBuf;

const DITHER_SIXTEENTHS: i16 = 14;
const CROP_WITHOUT_UPSCALING: f64 = 0.15;
/// The encoder sees only the 4 nearest colours, so it needs this much more freedom for the same file size.
const LOSSY_FOR_FOUR_CHOICES: f32 = 1.3;
/// Fixed, so the thread count never changes the file. Smaller strips spread better but compress worse.
const STRIP_PIXELS: usize = 1 << 15;
const MIN_STRIP_ROWS: usize = 12;
const MAX_STRIPS: usize = 32;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Normal,
    Loop,
    Shimmy,
}

pub struct Options {
    pub mode: Mode,
    pub width: Option<usize>,
    pub delay_ms: u32,
    pub lossy: f32,
    pub threads: usize,
}

struct Loaded {
    planes: [Plane; 3],
    /// The same at the size alignment works at.
    small: Vec<Image<1>>,
}

/// The photos, decoded no larger than `width` needs.
fn load(paths: &[PathBuf], width: Option<usize>, crop_room: bool) -> Res<Vec<Loaded>> {
    let photos = paths.par_iter().map(|p| Photo::open(p)).collect::<Res<Vec<_>>>()?;
    let shrink = |p: &Photo| {
        let Some(w) = width.filter(|&w| if crop_room { w < p.w } else { w != p.w }) else { return 1 };
        let room = if crop_room { 1.0 - CROP_WITHOUT_UPSCALING } else { 1.0 };
        let w = if crop_room { p.w.min((w as f64 / room).ceil() as usize) } else { w };
        let fits = (p.w / w).min(p.h / scaled_height(p.w, p.h, w));
        [8, 4, 2].into_iter().find(|&d| fits >= d).unwrap_or(1)
    };
    let jobs: Vec<_> = photos.iter().enumerate().flat_map(|(i, p)| (0..p.jpeg.as_ref().map_or(0, |j| j.pieces())).step_by(2).map(move |k| (i, k))).collect();
    let mut pieces = jobs.into_par_iter().with_max_len(1).filter_map(|(i, k)| Some(photos[i].jpeg.as_ref()?.two_pieces(k))).flatten_iter().collect::<Vec<_>>().into_iter();
    let taken: Vec<Vec<_>> = photos.iter().map(|p| pieces.by_ref().take(p.jpeg.as_ref().map_or(0, |j| j.pieces().next_multiple_of(2))).collect()).collect();
    let blocks: Vec<Option<Blocks>> = photos.par_iter().zip(taken).map(|(p, t)| p.jpeg.as_ref()?.stitch(t)).collect();
    let mut planes: Vec<Option<[Plane; 3]>> = photos.iter().zip(&blocks).map(|(p, b)| b.as_ref().and(p.jpeg.as_ref()).map(|j| j.planes(shrink(p)))).collect();
    let mut rows = Vec::new();
    for ((photo, blocks), planes) in photos.iter().zip(&blocks).zip(&mut planes) {
        let (Some(jpeg), Some(blocks), Some(planes)) = (&photo.jpeg, blocks, planes) else { continue };
        let n = jpeg.mcus().1;
        let [y, cb, cr] = planes.each_mut().map(|p| {
            let size = p.data.len() / n;
            p.data.chunks_exact_mut(size)
        });
        rows.extend(y.zip(cb).zip(cr).enumerate().map(|(row, ((y, cb), cr))| (jpeg, blocks, shrink(photo), row, [y, cb, cr])));
    }
    rows.into_par_iter().for_each(|(jpeg, blocks, shrink, row, out)| jpeg.fill(blocks, row, shrink, out));
    photos.par_iter().zip(&blocks).zip(planes).map(|((p, blocks), planes)| {
        let planes = p.upright(match planes {
            Some(planes) => planes,
            None => p.decode_any()?,
        });
        if !crop_room {
            return Ok(Loaded { planes, small: vec![] });
        }
        let small = p.jpeg.as_ref().zip(blocks.as_ref()).filter(|_| p.w.min(p.h) >= 8 * ANALYSIS_WIDTH.min(p.w));
        let small = small.map(|(jpeg, blocks)| p.upright(jpeg.thumbnail(blocks)));
        let small = small.as_ref().unwrap_or(&planes).par_iter().with_max_len(1).map(|s| s.analysis_copy(p.w, p.h)).collect();
        Ok(Loaded { planes, small })
    }).collect()
}

fn same_size(photos: &[Loaded]) -> Res<(usize, usize)> {
    let size = photos.first().map(|p| (p.planes[0].w, p.planes[0].h)).ok_or("no images")?;
    if photos.iter().any(|p| (p.planes[0].w, p.planes[0].h) != size) {
        return Err("photos differ in size".into());
    }
    Ok(size)
}

/// The photos cropped, evened and resized as the mode asks, and whether that made them larger.
fn frames(paths: &[PathBuf], o: &Options) -> Res<(Vec<Frame>, bool)> {
    let mut photos = load(paths, o.width, o.mode == Mode::Shimmy)?;
    let (w, h) = same_size(&photos)?;
    let mut boxes = vec![[0, 0, w, h]; photos.len()];
    let mut even = vec![[1.0; 3]; photos.len()];
    if o.mode == Mode::Shimmy {
        let small: Vec<Vec<Image<1>>> = photos.iter_mut().map(|p| std::mem::take(&mut p.small)).collect();
        let luma: Vec<&Image<1>> = small.iter().map(|p| &p[0]).collect();
        if let Some(al) = find(&luma) {
            let luma: Vec<&Plane> = photos.iter().map(|p| &p.planes[0]).collect();
            boxes = crop_boxes(w, h, &refine(&luma, &al)).ok_or("the frames don't overlap")?;
            even = gains(&small_crops(small, &al)?);
        }
    }
    let (cw, ch) = (boxes[0][2] - boxes[0][0], boxes[0][3] - boxes[0][1]);
    let to = o.width.filter(|&to| to != cw).map(|to| (to, scaled_height(cw, ch, to)));
    let frames = photos.into_par_iter().zip(boxes).zip(even).map(|((photo, b), gains)| {
        let planes = photo.planes;
        let Some((tw, th)) = to else {
            return Ok(Frame { left: b[0], top: b[1], w: cw, h: ch, gains, ..Frame::new(planes) });
        };
        let small = planes.par_iter().map(|p| p.resized(b, (w, h), tw, th)).collect::<Res<Vec<_>>>()?;
        Ok(Frame { gains, ..Frame::new(small.try_into().map_err(|_| "three planes")?) })
    }).collect::<Res<_>>()?;
    Ok((frames, to.is_some_and(|(tw, _)| tw > cw)))
}

fn small_crops(planes: Vec<Vec<Image<1>>>, al: &Alignment) -> Res<Vec<Image<3>>> {
    let rgb = |p: Vec<Image<1>>| -> Res<Image<3>> {
        let planes: Vec<Plane> = p.into_iter().map(Plane::from).collect();
        let (w, h) = (planes[0].w, planes[0].h);
        Ok(Image { w, h, data: Frame::new(planes.try_into().map_err(|_| "three planes")?).rgb() })
    };
    let small = planes.into_par_iter().map(rgb).collect::<Res<Vec<_>>>()?;
    let (sw, sh) = (small[0].w, small[0].h);
    let shifts: Vec<_> = al.shifts.iter().map(|s| (round(s.0 * sw as f64), round(s.1 * sh as f64))).collect();
    let boxes = crop_boxes(sw, sh, &shifts).ok_or("the frames don't overlap")?;
    Ok(small.iter().zip(boxes).map(|(s, b)| s.crop(b)).collect())
}

/// Every frame's image data. `search`: slower, but smaller for pictures with many interchangeable colours.
fn strips(frames: &[Frame], colours: &[[u8; 3]], lossy: f32, min: u32, search: bool) -> Res<Vec<Vec<u8>>> {
    let (w, h) = (frames[0].w, frames[0].h);
    let count = (w * h / STRIP_PIXELS).min(h / MIN_STRIP_ROWS).max(1).next_multiple_of(8).min(MAX_STRIPS).min(h);
    let strips: Vec<Strip> = frames.iter().flat_map(|f| (0..count).map(move |i| Strip { frame: f, top: h * i / count, bottom: h * (i + 1) / count })).collect();
    let strips: Vec<Bits> = if search {
        let pal = Pal::new(colours.as_flattened()).ok_or("empty palette")?;
        let lut: Vec<u8> = (0..crowded::LUT_SLICES).into_par_iter().flat_map_iter(|i| core::nearest_slice(&pal, i)).collect();
        strips.into_par_iter().with_max_len(1).map(|s| crowded::encode(s, colours, &lut, min, lossy, DITHER_SIXTEENTHS.into())).collect()
    } else {
        let choices: Vec<u32> = (0..encoder::SLICES).into_par_iter().flat_map_iter(|i| encoder::choices(colours, lossy * LOSSY_FOR_FOUR_CHOICES, i)).collect();
        let choices: &Choices = choices[..].try_into()?;
        strips.par_chunks(encoder::L).with_max_len(1).flat_map_iter(|s| encoder::encode(s, colours, choices, min, DITHER_SIXTEENTHS)).collect()
    };
    Ok(strips.par_chunks(count).map(|f| core::join(f, min)).collect())
}

pub fn encode(paths: &[PathBuf], o: &Options) -> Res<Vec<u8>> {
    rayon::ThreadPoolBuilder::new().num_threads(o.threads).build()?.install(|| encode_here(paths, o))
}

fn encode_here(paths: &[PathBuf], o: &Options) -> Res<Vec<u8>> {
    let (frames, enlarged) = frames(paths, o)?;
    let (w, h) = (frames[0].w, frames[0].h);
    let (Ok(w16), Ok(h16)) = (u16::try_from(w), u16::try_from(h)) else {
        return Err(format!("{w}x{h} is too big for a GIF (max 65535 a side)").into());
    };
    let (mut colours, exact) = core::palette(&frames, 256);
    let bits = (usize::BITS - (colours.len() - 1).leading_zeros()).max(1);
    let min = bits.max(2);
    let data: Vec<Vec<u8>> = if exact {
        let pal = Pal::new(colours.as_flattened()).ok_or("empty palette")?;
        frames.par_iter().map(|f| core::join(&[core::encode_exact(&f.rgb(), &pal, min)], min)).collect()
    } else {
        encoder::by_likeness(&mut colours);
        strips(&frames, &colours, o.lossy, min, enlarged || crowded::is_crowded(&colours))?
    };

    let mut order: Vec<usize> = (0..frames.len()).collect();
    if o.mode != Mode::Normal {
        order.extend((1..frames.len().saturating_sub(1)).rev());
    }
    let mut out = Vec::with_capacity(order.iter().map(|&i| data[i].len() + 32).sum::<usize>() + 1024);
    out.extend(b"GIF89a");
    out.extend(w16.to_le_bytes());
    out.extend(h16.to_le_bytes());
    out.extend([0xF0 | (bits as u8 - 1), 0, 0]);
    out.extend(colours.as_flattened());
    out.resize(13 + (3 << bits), 0);
    if o.mode != Mode::Normal {
        out.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    }
    let delay = u16::try_from(round(o.delay_ms as f64 / 10.0))?;
    for i in order {
        out.extend(b"\x21\xf9\x04\x04");
        out.extend(delay.to_le_bytes());
        out.extend([0, 0, 0x2c, 0, 0, 0, 0]);
        out.extend(w16.to_le_bytes());
        out.extend(h16.to_le_bytes());
        out.push(0);
        out.extend(&data[i]);
    }
    out.push(0x3b);
    Ok(out)
}
