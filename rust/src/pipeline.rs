use crate::align::{analysis_copy, apply_gains, crop_boxes, find, gains, refine, scaled_height};
use crate::core::{self, Bits, LUT_SLICES, Lut, Pal, Strip};
use crate::image::{Image, Photo, Res};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const DITHER_SIXTEENTHS: i32 = 14;
/// Fixed, so the thread count never changes the file.
const STRIP_PIXELS: usize = 1 << 18;
const CROP_WITHOUT_UPSCALING: f64 = 0.15;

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

fn par_map<T: Send, R: Send>(threads: usize, items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let work: Vec<_> = items.into_iter().map(|t| Mutex::new((Some(t), None))).collect();
    let next = AtomicUsize::new(0);
    let run = || {
        while let Some(slot) = work.get(next.fetch_add(1, Relaxed)) {
            let mut slot = slot.lock().unwrap();
            slot.1 = slot.0.take().map(&f);
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads.min(work.len()) {
            s.spawn(run);
        }
        run();
    });
    work.into_iter().filter_map(|m| m.into_inner().unwrap().1).collect()
}

fn load(path: &Path, width: Option<usize>) -> Res<Image<3>> {
    let photo = Photo::open(path)?;
    let Some(w) = width.filter(|&w| w != photo.w) else {
        return Ok(photo.decode(None)?.upright(photo.orientation));
    };
    let h = scaled_height(photo.w, photo.h, w);
    let (raw_w, raw_h) = if photo.is_sideways() { (h, w) } else { (w, h) };
    Ok(photo.decode(Some((w, h)))?.resize_lanczos(raw_w, raw_h)?.upright(photo.orientation))
}

fn load_with_crop_room(path: &Path, width: Option<usize>) -> Res<Image<3>> {
    let photo = Photo::open(path)?;
    let at_least = width.filter(|&w| w < photo.w).map(|w| {
        let tw = photo.w.min((w as f64 / (1.0 - CROP_WITHOUT_UPSCALING)).ceil() as usize);
        (tw, scaled_height(photo.w, photo.h, tw))
    });
    Ok(photo.decode(at_least)?.upright(photo.orientation))
}

fn same_size(frames: &[Image<3>]) -> Res<(usize, usize)> {
    let size = frames.first().map(|f| (f.w, f.h)).ok_or("no images")?;
    if frames.iter().any(|f| (f.w, f.h) != size) {
        return Err("photos differ in size".into());
    }
    Ok(size)
}

fn aligned_and_even(paths: &[PathBuf], o: &Options) -> Res<Vec<Image<3>>> {
    let t = o.threads;
    let mut frames = par_map(t, paths.iter().collect(), |p| load_with_crop_room(p, o.width)).into_iter().collect::<Res<Vec<_>>>()?;
    let (w, h) = same_size(&frames)?;
    let mut smalls = par_map(t, frames.iter().collect(), analysis_copy);
    if let Some(al) = find(&smalls) {
        let no_overlap = "the frames don't overlap";
        let boxes = crop_boxes(w, h, &refine(&frames, &al)).ok_or(no_overlap)?;
        let (sw, sh) = (smalls[0].w, smalls[0].h);
        let small_px = |s: &(f64, f64)| (crate::align::round(s.0 * sw as f64), crate::align::round(s.1 * sh as f64));
        let small_boxes = crop_boxes(sw, sh, &al.shifts.iter().map(small_px).collect::<Vec<_>>()).ok_or(no_overlap)?;
        smalls = smalls.iter().zip(small_boxes).map(|(s, b)| s.crop(b)).collect();
        let jobs = frames.into_iter().zip(boxes).zip(gains(&smalls)).collect();
        frames = par_map(t, jobs, |((f, b), g)| {
            let mut f = f.crop(b);
            apply_gains(&mut f, g);
            f
        });
    }
    let (cw, ch) = (frames[0].w, frames[0].h);
    if let Some(w) = o.width.filter(|&w| w != cw) {
        let h = scaled_height(cw, ch, w);
        frames = par_map(t, frames, |f| f.resize_lanczos(w, h)).into_iter().collect::<Res<_>>()?;
    }
    Ok(frames)
}

pub fn encode(paths: &[PathBuf], o: &Options) -> Res<Vec<u8>> {
    let frames = if o.mode == Mode::Shimmy {
        aligned_and_even(paths, o)?
    } else {
        par_map(o.threads, paths.iter().collect(), |p| load(p, o.width)).into_iter().collect::<Res<Vec<_>>>()?
    };
    let (w, h) = same_size(&frames)?;
    let (Ok(w16), Ok(h16)) = (u16::try_from(w), u16::try_from(h)) else {
        return Err(format!("{w}x{h} is too big for a GIF (max 65535 a side)").into());
    };
    let px: Vec<&[u8]> = frames.iter().map(|f| &f.data[..]).collect();
    let (rgb, exact) = core::palette(&px, w, h, 256);
    let pal = Pal::new(&rgb).ok_or("empty palette")?;
    let bits = (usize::BITS - (pal.len() - 1).leading_zeros()).max(1);
    let min = bits.max(2);
    let slices = if exact { 0 } else { LUT_SLICES };
    let lut = par_map(o.threads, (0..slices).collect(), |i| core::lut_slice(&pal, i)).concat();
    // few colours make long runs, which strips would cut short
    let count = if exact { 1 } else { (w * h / STRIP_PIXELS).clamp(1, h) };
    let strip = |i: usize| Strip { top: h * i / count, bottom: h * (i + 1) / count, last: i + 1 == count };
    let jobs = px.iter().flat_map(|f| (0..count).map(move |i| (*f, strip(i)))).collect();
    let mut strips = par_map(o.threads, jobs, |(f, s)| match <&Lut>::try_from(&lut[..]) {
        Ok(lut) => core::encode(f, w, &pal, lut, min, o.lossy, DITHER_SIXTEENTHS, s),
        Err(_) => core::encode_exact(f, &pal, min),
    });
    let mut by_frame: Vec<Vec<Bits>> = Vec::new();
    while !strips.is_empty() {
        by_frame.push(strips.drain(..count).collect());
    }
    let data = par_map(o.threads, by_frame, |f| core::join(&f, min));

    let mut out = Vec::with_capacity(data.iter().map(Vec::len).sum::<usize>() * 2 + 1024);
    out.extend(b"GIF89a");
    out.extend(w16.to_le_bytes());
    out.extend(h16.to_le_bytes());
    out.extend([0xF0 | (bits as u8 - 1), 0, 0]);
    out.extend(&rgb);
    out.resize(13 + (3 << bits), 0);
    let mut order: Vec<usize> = (0..frames.len()).collect();
    if o.mode != Mode::Normal {
        order.extend((1..frames.len().saturating_sub(1)).rev());
        out.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    }
    let delay = u16::try_from(crate::align::round(o.delay_ms as f64 / 10.0))?;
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
