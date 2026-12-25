use crate::align::{ANALYSIS_WIDTH, Alignment, Point, Status, crop_boxes, find, gains, refine, round, scaled_height};
use crate::core::{self, Bits, Pal};
use crate::crowded;
use crate::encoder::{self, Choices, Strip};
use crate::error::Res;
use crate::frame::{Frame, Planes};
use crate::image::{Image, MAX_PIXELS, Photo, Source};
use crate::jpeg::{Blocks, Plane};
use rayon::prelude::*;

const DITHER_SIXTEENTHS: i16 = 14;
const CROP_WITHOUT_UPSCALING: f64 = 0.15;
/// The encoder sees only the 4 nearest colours, so it needs this much more freedom for the same file size.
const LOSSY_FOR_FOUR_CHOICES: f32 = 1.3;
/// Above this, many more than 4 colours would do for a pixel.
const LOSSY_WITH_FEW_CHOICES: f32 = 8.0;
/// Fixed, so the thread count never changes the file. Smaller strips spread better but compress worse.
const STRIP_PIXELS: usize = 1 << 15;
/// So few colours repeat in long runs, which cuts and near misses would shorten.
const FEW_COLOURS: usize = 128;
const VERY_FEW_COLOURS: usize = 16;
const MIN_STRIP_ROWS: usize = 12;
const MAX_STRIPS: usize = 32;
const MAX_SIDE: usize = 65535;
const MAX_THREADS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Once, in order.
    Normal,
    /// 1-2-3-4-3-2, forever.
    Loop,
    /// Loop, lined up on the centre and evened out.
    Shimmy,
}

#[derive(Clone, Debug)]
pub enum Align {
    /// The centre in shimmy mode, else off.
    ByMode,
    Off,
    At(Point),
    /// As an earlier GIF of the same shot, such as its preview.
    Reuse(Alignment),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub mode: Mode,
    /// Of the finished GIF; None keeps the photos' size.
    pub width: Option<usize>,
    pub delay_ms: f64,
    /// Playback order as photo indexes; None = the mode's.
    pub order: Option<Vec<usize>>,
    pub colors: usize,
    pub dither: bool,
    /// How much further (RGB distance) than the nearest colour a pixel's may be, for a smaller file.
    pub lossy: f32,
    /// None = one per core. WebAssembly without threads always uses one.
    pub threads: Option<usize>,
    pub align: Align,
    /// Even out brightness and colour between the photos; None = when aligning.
    pub even: Option<bool>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            mode: Mode::Shimmy,
            width: None,
            delay_ms: 100.0,
            order: None,
            colors: 256,
            dither: true,
            lossy: 4.0,
            threads: None,
            align: Align::ByMode,
            even: None,
        }
    }
}

pub struct Shot {
    pub gif: Vec<u8>,
    /// None when alignment was off.
    pub alignment: Option<Alignment>,
}

/// Back and forth: 4 photos -> 0 1 2 3 2 1.
pub fn wiggle_order(n: usize) -> Vec<usize> {
    (0..n).chain((1..n.saturating_sub(1)).rev()).collect()
}

struct Loaded {
    planes: Planes,
    /// The photo's own size, before any shrinking.
    size: (usize, usize),
    /// The same at the size alignment works at.
    small: Vec<Image<1>>,
}

/// The photos, decoded no larger than `width` needs. `lining_up`: with room to crop, and small copies.
fn load(sources: &[&Source], width: Option<usize>, lining_up: bool) -> Res<Vec<Loaded>> {
    let photos = sources.par_iter().map(|p| Photo::open(p)).collect::<Res<Vec<_>>>()?;
    // lining up compares the photos pixel by pixel, so they must all shrink or none
    let any_as_pixels = photos.iter().any(|p| p.is_pixels());
    let shrink = |p: &Photo| {
        if lining_up && any_as_pixels {
            return 1;
        }
        let Some(w) = width.filter(|&w| if lining_up { w < p.w } else { w != p.w }) else { return 1 };
        let w = if lining_up { p.w.min((w as f64 / (1.0 - CROP_WITHOUT_UPSCALING)).ceil() as usize) } else { w };
        let fits = (p.w / w).min(p.h / scaled_height(p.w, p.h, w));
        [8, 4, 2].into_iter().find(|&d| fits >= d).unwrap_or(1)
    };
    let pieces = |p: &Photo| p.jpeg().map_or(0, |j| j.pieces());
    let jobs: Vec<_> =
        photos.iter().flat_map(|p| p.jpeg().into_iter().flat_map(|j| (0..j.pieces()).step_by(2).map(move |k| (j, k)))).collect();
    let mut done = jobs.into_par_iter().flat_map_iter(|(j, k)| j.two_pieces(k)).collect::<Vec<_>>().into_iter();
    let taken: Vec<Vec<_>> = photos.iter().map(|p| done.by_ref().take(pieces(p).next_multiple_of(2)).collect()).collect();
    let blocks: Vec<Option<Blocks>> = photos.par_iter().zip(taken).map(|(p, t)| p.jpeg()?.stitch(t)).collect();
    let mut planes: Vec<Option<[Plane; 3]>> =
        photos.iter().zip(&blocks).map(|(p, b)| b.as_ref().and(p.jpeg()).map(|j| j.planes(shrink(p)))).collect();
    let mut rows = Vec::new();
    for ((photo, blocks), planes) in photos.iter().zip(&blocks).zip(&mut planes) {
        let (Some(jpeg), Some(blocks), Some(planes)) = (photo.jpeg(), blocks, planes) else { continue };
        let n = jpeg.mcus().1;
        let [y, cb, cr] = planes.each_mut().map(|p| {
            let size = p.data.len() / n;
            p.data.chunks_exact_mut(size)
        });
        rows.extend(y.zip(cb).zip(cr).enumerate().map(|(row, ((y, cb), cr))| (jpeg, blocks, shrink(photo), row, [y, cb, cr])));
    }
    rows.into_par_iter().for_each(|(jpeg, blocks, shrink, row, out)| jpeg.fill(blocks, row, shrink, out));
    let thumbnails: Vec<Option<Planes>> = photos
        .par_iter()
        .zip(&blocks)
        .map(|(p, blocks)| {
            let big_enough = lining_up && p.w.min(p.h) >= 8 * ANALYSIS_WIDTH.min(p.w);
            let of = p.jpeg().zip(blocks.as_ref()).filter(|_| big_enough).map(|(j, blocks)| j.thumbnail(blocks))?;
            Some(Planes { of, rgb: false }.upright(p.orientation))
        })
        .collect();
    photos
        .into_par_iter()
        .zip(planes)
        .zip(thumbnails)
        .map(|((p, planes), thumbnail)| {
            let (w, h, orientation, shrink) = (p.w, p.h, p.orientation, shrink(&p));
            let planes = match planes {
                Some(of) => Planes { of, rgb: false },
                None => p.decode(shrink as u32)?,
            }
            .upright(orientation);
            let from = thumbnail.as_ref().unwrap_or(&planes);
            let small =
                if lining_up { from.of.par_iter().with_max_len(1).map(|s| s.analysis_copy(w, h)).collect() } else { vec![] };
            Ok(Loaded { planes, size: (w, h), small })
        })
        .collect()
}

fn same_size(mut sizes: Vec<(usize, usize)>) -> Res<(usize, usize)> {
    sizes.sort_unstable();
    sizes.dedup();
    match sizes[..] {
        [size] => Ok(size),
        _ => Err(format!("photos differ in size: {sizes:?}").into()),
    }
}

struct Prepared {
    frames: Vec<Frame>,
    alignment: Option<Alignment>,
    enlarged: bool,
}

/// The photos lined up, cropped, evened and resized. `align` counts frames among these photos.
fn prepare(sources: &[&Source], width: Option<usize>, align: &Align, even: bool) -> Res<Prepared> {
    let lining_up = even || !matches!(align, Align::Off);
    let mut photos = load(sources, width, lining_up)?;
    let n = photos.len();
    let mut boxes = None;
    let mut lighting = vec![[1.0; 3]; n];
    let mut alignment = None;
    if lining_up {
        same_size(photos.iter().map(|p| p.size).collect())?;
        let (w, h) = same_size(photos.iter().map(|p| (p.planes.of[0].w, p.planes.of[0].h)).collect())?;
        let mut small = small_photos(&mut photos)?;
        let aspect = w as f64 / h as f64;
        alignment = match align {
            Align::Reuse(al) if al.fits(n, aspect) => Some(al.clone()),
            Align::Reuse(_) => return Err("alignment was made for a different shot".into()),
            Align::At(at) => {
                let luma: Vec<Image<1>> = small.iter().map(Image::luma).collect();
                Some(find(&luma.iter().collect::<Vec<_>>(), *at, aspect))
            }
            Align::Off | Align::ByMode => None,
        };
        if let Some(al) = alignment.as_ref().filter(|al| al.status != Status::None) {
            let no_overlap = "the frames don't overlap";
            let luma: Vec<_> = photos.par_iter().map(|p| p.planes.luma()).collect();
            boxes = Some(crop_boxes(w, h, &refine(&luma.iter().map(|l| &**l).collect::<Vec<_>>(), al)).ok_or(no_overlap)?);
            let (sw, sh) = (small[0].w, small[0].h);
            let shifts: Vec<_> = al.shifts.iter().map(|s| (round(s.0 * sw as f64), round(s.1 * sh as f64))).collect();
            let small_boxes = crop_boxes(sw, sh, &shifts).ok_or(no_overlap)?;
            small = small.iter().zip(small_boxes).map(|(s, b)| s.crop(b)).collect();
        }
        if even {
            lighting = match &alignment {
                Some(al) if !al.gains.is_empty() => al.gains.clone(),
                Some(al) if al.status == Status::None => lighting,
                _ => gains(&small),
            };
            if let Some(al) = &mut alignment {
                al.gains = lighting.clone();
            }
        }
    }
    let frames: Vec<(Frame, bool)> = photos
        .into_par_iter()
        .zip(lighting)
        .enumerate()
        .map(|(i, (photo, gains))| {
            let own = (photo.planes.of[0].w, photo.planes.of[0].h);
            let area = boxes.as_ref().map_or([0, 0, own.0, own.1], |b| b[i]);
            let (cw, ch) = (area[2] - area[0], area[3] - area[1]);
            // uncropped, the photo's own size gives the shape most exactly
            let shape = if boxes.is_some() { (cw, ch) } else { photo.size };
            let to = width.map(|to| (to, scaled_height(shape.0, shape.1, to))).filter(|&to| to != (cw, ch));
            let Some((tw, th)) = to else {
                return Ok((Frame { left: area[0], top: area[1], w: cw, h: ch, gains, ..Frame::new(photo.planes) }, false));
            };
            if th > MAX_SIDE || tw * th > MAX_PIXELS {
                return Err(format!("a {tw}x{th} GIF is too big: at most {MAX_SIDE} px a side and {MAX_PIXELS} in all").into());
            }
            let Planes { of: [y, cb, cr], rgb } = photo.planes;
            let resized = |p: Plane| p.resized(area, own, tw, th);
            let (y, (cb, cr)) = rayon::join(|| resized(y), || rayon::join(|| resized(cb), || resized(cr)));
            Ok((Frame { gains, ..Frame::new(Planes { of: [y?, cb?, cr?], rgb }) }, tw > cw))
        })
        .collect::<Res<_>>()?;
    let (frames, larger): (Vec<Frame>, Vec<bool>) = frames.into_iter().unzip();
    same_size(frames.iter().map(|f| (f.w, f.h)).collect())?;
    Ok(Prepared { frames, alignment, enlarged: larger.contains(&true) })
}

fn small_photos(photos: &mut [Loaded]) -> Res<Vec<Image<3>>> {
    photos
        .par_iter_mut()
        .map(|p| {
            let planes: Vec<Plane> = std::mem::take(&mut p.small).into_iter().map(Plane::from).collect();
            let (w, h) = (planes[0].w, planes[0].h);
            let of = planes.try_into().map_err(|_| "a photo has three planes")?;
            Ok(Image { w, h, data: Frame::new(Planes { of, rgb: p.planes.rgb }).rgb() })
        })
        .collect()
}

/// Every frame's image data. `search`: slower, but smaller for pictures with many interchangeable colours.
fn strips(frames: &[Frame], colours: &[[u8; 3]], o: &Options, min: u32, search: bool) -> Res<Vec<Vec<u8>>> {
    let (w, h) = (frames[0].w, frames[0].h);
    let strength = if o.dither { DITHER_SIXTEENTHS } else { 0 };
    // no two colours are further apart
    let lossy = o.lossy.min(442.0);
    let long_runs = colours.len() <= VERY_FEW_COLOURS || !o.dither;
    let at_least = if long_runs { STRIP_PIXELS * 16 } else { STRIP_PIXELS };
    let count = (w * h / at_least).min(h / MIN_STRIP_ROWS).max(1);
    // the fast encoder works on 8 or 16 strips at a time
    let count = if search { count } else { count.next_multiple_of(8) }.min(MAX_STRIPS).min(h);
    let strips: Vec<Strip> = frames
        .iter()
        .flat_map(|f| (0..count).map(move |i| Strip { frame: f, top: h * i / count, bottom: h * (i + 1) / count }))
        .collect();
    let strips: Vec<Bits> = if search {
        let lut: Vec<u8> = (0..encoder::SLICES)
            .into_par_iter()
            .flat_map_iter(|i| encoder::choices(colours, 0.0, i).into_iter().map(|c| c as u8))
            .collect();
        strips.into_par_iter().with_max_len(1).map(|s| crowded::encode(s, colours, &lut, min, lossy, strength.into())).collect()
    } else {
        let choices: Vec<u32> = (0..encoder::SLICES)
            .into_par_iter()
            .flat_map_iter(|i| encoder::choices(colours, lossy * LOSSY_FOR_FOUR_CHOICES, i))
            .collect();
        let choices: &Choices = choices[..].try_into().map_err(|_| "one choice per colour cell")?;
        strips
            .par_chunks(encoder::L)
            .with_max_len(1)
            .flat_map_iter(|s| encoder::encode(s, colours, choices, min, strength))
            .collect()
    };
    Ok(strips.par_chunks(count).map(|f| core::join(f, min)).collect())
}

fn is_unsupported(e: &dyn std::error::Error) -> bool {
    e.source().and_then(|e| e.downcast_ref::<std::io::Error>()).is_some_and(|e| e.kind() == std::io::ErrorKind::Unsupported)
}

/// The GIF of a shot, and how it was lined up.
pub fn encode_shot(photos: &[Source], o: &Options) -> Res<Shot> {
    let n = photos.len();
    if n == 0 {
        return Err("no images".into());
    }
    if o.width.is_some_and(|w| !(1..=MAX_SIDE).contains(&w)) {
        return Err(format!("width must be 1..{MAX_SIDE}, got {}", o.width.unwrap_or(0)).into());
    }
    if !(o.lossy >= 0.0 && o.lossy.is_finite()) {
        return Err(format!("lossy must be a finite number >= 0, got {}", o.lossy).into());
    }
    if !(1..=256).contains(&o.colors) {
        return Err(format!("colors must be 1..256, got {}", o.colors).into());
    }
    // GIF delays are in 1/100 s
    let delay = (o.delay_ms / 10.0).round_ties_even();
    if !(0.0..=65535.0).contains(&delay) {
        return Err(format!("delay {} ms is outside 0..655350", o.delay_ms).into());
    }
    let order = o.order.clone().unwrap_or_else(|| if o.mode == Mode::Normal { (0..n).collect() } else { wiggle_order(n) });
    if order.is_empty() || order.iter().any(|&i| i >= n) {
        return Err(format!("order {order:?} must pick from frames 0..{}", n - 1).into());
    }
    let mut used = order.clone();
    used.sort_unstable();
    used.dedup();
    let place =
        |photo: usize| used.binary_search(&photo).map_err(|_| format!("align frame {photo} isn't played in order {order:?}"));
    let centre = Point { x: 0.5, y: 0.5, frame: None };
    let align = match &o.align {
        Align::ByMode if o.mode == Mode::Shimmy => Align::At(centre),
        Align::ByMode => Align::Off,
        Align::At(p) if !(p.x.is_finite() && p.y.is_finite()) => return Err("align must be two finite numbers".into()),
        Align::At(p) => Align::At(Point { frame: p.frame.map(place).transpose()?, ..*p }),
        other => other.clone(),
    };
    let even = o.even.unwrap_or(!matches!(align, Align::Off));
    let sources: Vec<&Source> = used.iter().map(|&i| &photos[i]).collect();
    let order = order.iter().map(|&i| place(i)).collect::<Result<Vec<_>, _>>()?;
    let make = || {
        let p = prepare(&sources, o.width, &align, even)?;
        Ok(Shot { gif: write(&p, &order, delay as u16, o)?, alignment: p.alignment })
    };
    match rayon::ThreadPoolBuilder::new().num_threads(o.threads.unwrap_or(0).min(MAX_THREADS)).build() {
        Ok(pool) => pool.install(make),
        // on WebAssembly without threads; rayon runs on the calling thread there when it has no pool
        Err(e) if is_unsupported(&e) => make(),
        Err(e) => Err(e.to_string().into()),
    }
}

fn write(shot: &Prepared, order: &[usize], delay: u16, o: &Options) -> Res<Vec<u8>> {
    let frames = &shot.frames[..];
    let (w, h) = (frames[0].w, frames[0].h);
    let (Ok(w16), Ok(h16)) = (u16::try_from(w), u16::try_from(h)) else {
        return Err(format!("{w}x{h} is too big for a GIF (max {MAX_SIDE} a side)").into());
    };
    let (mut colours, exact) = core::palette(frames, o.colors);
    let bits = (usize::BITS - (colours.len() - 1).leading_zeros()).max(1);
    let min = bits.max(2);
    let data: Vec<Vec<u8>> = if exact {
        let pal = Pal::new(colours.as_flattened()).ok_or("empty palette")?;
        frames.par_iter().map(|f| core::join(&[core::encode_exact(&f.rgb(), &pal, min)], min)).collect()
    } else {
        encoder::by_likeness(&mut colours);
        let search = shot.enlarged
            || !o.dither
            || colours.len() <= FEW_COLOURS
            || o.lossy > LOSSY_WITH_FEW_CHOICES
            || crowded::is_crowded(&colours);
        strips(frames, &colours, o, min, search)?
    };
    let mut out = Vec::with_capacity(order.iter().map(|&i| data[i].len() + 32).sum::<usize>() + 1024);
    out.extend(b"GIF89a");
    out.extend(w16.to_le_bytes());
    out.extend(h16.to_le_bytes());
    out.extend([0xF0 | (bits as u8 - 1), 0, 0]);
    out.extend(colours.as_flattened());
    out.resize(13 + (3 << bits), 0);
    // forever; without this block, GIFs play once
    if o.mode != Mode::Normal {
        out.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    }
    for &i in order {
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
