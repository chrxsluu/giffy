//! Drop-in for the C `_giffy` module: same functions, arguments and errors.
use crate::core::{self, LUT_SIZE, Pal, Search};
use pyo3::buffer::PyBuffer;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use std::sync::atomic::AtomicU16;

const MAX_SIDE: isize = 65535;
const MATCH_MAX: isize = 4096;

fn bad<T>(msg: impl Into<String>) -> PyResult<T> {
    Err(PyValueError::new_err(msg.into()))
}

/// The buffer stays exported (so its size and address can't change) while `b` lives.
fn bytes(b: &PyBuffer<u8>) -> PyResult<&[u8]> {
    if !b.is_c_contiguous() {
        return bad("buffer must be contiguous");
    }
    if b.len_bytes() == 0 {
        return Ok(&[]);
    }
    Ok(unsafe { std::slice::from_raw_parts(b.buf_ptr().cast(), b.len_bytes()) })
}

fn size(w: isize, h: isize) -> PyResult<(usize, usize)> {
    if !(1..=MAX_SIDE).contains(&w) || !(1..=MAX_SIDE).contains(&h) {
        return bad(format!("image size {w}x{h} is outside 1..{MAX_SIDE}"));
    }
    Ok((w as usize, h as usize))
}

fn pal(b: &PyBuffer<u8>) -> PyResult<Pal> {
    Pal::new(bytes(b)?).ok_or_else(|| PyValueError::new_err("palette must hold 1 to 256 RGB colours"))
}

#[pyfunction]
fn palette<'py>(py: Python<'py>, frames: Vec<PyBuffer<u8>>, w: isize, h: isize, k: i32) -> PyResult<(Bound<'py, PyBytes>, bool)> {
    let (w, h) = size(w, h)?;
    if !(1..=256).contains(&k) {
        return bad("colours must be 1..256");
    }
    if frames.is_empty() {
        return bad("no frames");
    }
    let px = frames.iter().map(bytes).collect::<PyResult<Vec<_>>>()?;
    if px.iter().any(|f| f.len() != w * h * 3) {
        return bad("frame buffer is not w*h*3 bytes");
    }
    let (rgb, exact) = py.detach(|| core::palette(&px, w, h, k as usize));
    Ok((PyBytes::new(py, &rgb), exact))
}

#[pyfunction]
fn remap<'py>(py: Python<'py>, rgb: PyBuffer<u8>, w: isize, h: isize, palette: PyBuffer<u8>) -> PyResult<Bound<'py, PyBytes>> {
    let (w, h) = size(w, h)?;
    let (p, px) = (pal(&palette)?, bytes(&rgb)?);
    if px.len() != w * h * 3 {
        return bad("rgb buffer is not w*h*3 bytes");
    }
    Ok(PyBytes::new(py, &py.detach(|| core::remap(px, &p))))
}

#[pyfunction]
fn lzw<'py>(py: Python<'py>, indices: PyBuffer<u8>, min: i32) -> PyResult<Bound<'py, PyBytes>> {
    if !(2..=8).contains(&min) {
        return bad("min code size must be 2..8");
    }
    let idx = bytes(&indices)?;
    if idx.is_empty() {
        return bad("no pixels");
    }
    match py.detach(|| core::lzw(idx, min as u32)) {
        Some(out) => Ok(PyBytes::new(py, &out)),
        None => bad("index too big for the min code size"),
    }
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
fn encode<'py>(
    py: Python<'py>, rgb: PyBuffer<u8>, w: isize, h: isize, palette: PyBuffer<u8>, lut: PyBuffer<u8>, min: i32,
    lossy: f64, strength: i32,
) -> PyResult<Bound<'py, PyBytes>> {
    let (w, h) = size(w, h)?;
    let (p, px) = (pal(&palette)?, bytes(&rgb)?);
    if px.len() != w * h * 3 {
        return bad("rgb buffer is not w*h*3 bytes");
    }
    if lut.readonly() || lut.len_bytes() != LUT_SIZE * 2 || !(lut.buf_ptr() as usize).is_multiple_of(2) {
        return bad("bad lut buffer");
    }
    if !(2..=8).contains(&min) || p.len() > 1 << min {
        return bad("min code size doesn't fit the palette");
    }
    if !(0.0..=255.0).contains(&lossy) {
        return bad("lossy must be 0..255");
    }
    if !(0..=16).contains(&strength) {
        return bad("strength must be 0..16");
    }
    // Writable, aligned, the right size and exported for the whole call; every access is atomic.
    let slots = unsafe { &*lut.buf_ptr().cast::<[AtomicU16; LUT_SIZE]>() };
    Ok(PyBytes::new(py, &py.detach(|| core::encode(px, w, &p, slots, min as u32, lossy as f32, strength))))
}

#[pyfunction]
#[pyo3(name = "match")]
#[allow(clippy::too_many_arguments)]
fn match_(
    py: Python<'_>, a: PyBuffer<u8>, b: PyBuffer<u8>, w: isize, h: isize, x: isize, y: isize, size_: isize, dx0: isize,
    dy0: isize, rx: isize, ry: isize,
) -> PyResult<(i64, i64, f64, f64, bool)> {
    let (uw, uh) = size(w, h)?;
    let (a, b) = (bytes(&a)?, bytes(&b)?);
    if a.len() != uw * uh || b.len() != uw * uh {
        return bad("luma buffers must be w*h bytes");
    }
    if !(2..=MATCH_MAX).contains(&size_) || x < 0 || y < 0 || x > w - size_ || y > h - size_ {
        return bad("the patch must lie inside the frame");
    }
    let side = -MAX_SIDE..=MAX_SIDE;
    if rx < 0 || ry < 0 || ![rx, ry, dx0, dy0].iter().all(|v| side.contains(v)) {
        return bad("search window out of range");
    }
    let s = Search {
        x: x as usize, y: y as usize, size: size_ as usize, dx0: dx0 as i64, dy0: dy0 as i64, rx: rx as usize, ry: ry as usize,
    };
    let m = py.detach(|| core::match_patch(a, b, uw, uh, &s));
    Ok((m.dx, m.dy, m.best, m.second, m.edge))
}

#[pymodule]
fn _giffy(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("LUT_SIZE", LUT_SIZE)?;
    m.add_function(wrap_pyfunction!(palette, m)?)?;
    m.add_function(wrap_pyfunction!(encode, m)?)?;
    m.add_function(wrap_pyfunction!(remap, m)?)?;
    m.add_function(wrap_pyfunction!(match_, m)?)?;
    m.add_function(wrap_pyfunction!(lzw, m)?)
}
