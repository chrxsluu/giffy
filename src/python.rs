//! What `python/giffy/__init__.py` calls.
use crate::{Align, Alignment, Error, MAX_PIXELS, Mode, Options, Point, Source, Status, encode_shot};
use pyo3::exceptions::{PyOSError, PyValueError};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedBytes;
use pyo3::types::PyBytes;
use std::path::PathBuf;

#[derive(FromPyObject)]
enum Photo {
    /// Width, height, packed RGB and EXIF orientation.
    Pixels(usize, usize, PyBackedBytes, u8),
    File(PathBuf),
}

/// The fields of giffy.Alignment, in order.
type AlignmentFields = (usize, (f64, f64), Vec<(f64, f64)>, [f64; 4], f64, String, f64, Vec<[f64; 3]>);

#[derive(FromPyObject)]
enum AlignTo {
    Reuse(AlignmentFields),
    Point(f64, f64, Option<i64>),
    /// "mode"
    ByMode(#[allow(dead_code)] String),
}

impl From<Error> for PyErr {
    fn from(e: Error) -> PyErr {
        match e {
            // the errno picks the subclass, such as FileNotFoundError
            Error::Io(path, e) => match e.raw_os_error() {
                Some(errno) => PyOSError::new_err((errno, e.to_string(), path)),
                None => e.into(),
            },
            Error::Photo(why) => PyOSError::new_err(why),
            Error::Argument(why) => PyValueError::new_err(why),
        }
    }
}

fn index(i: i64, what: &str) -> PyResult<usize> {
    usize::try_from(i).map_err(|_| PyValueError::new_err(format!("{what} must be 0 or more, got {i}")))
}

fn status(name: &str) -> PyResult<Status> {
    match name {
        "aligned" => Ok(Status::Aligned),
        "moved" => Ok(Status::Moved),
        "none" => Ok(Status::None),
        _ => Err(PyValueError::new_err(format!("unknown alignment status {name:?}"))),
    }
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
fn encode<'py>(
    py: Python<'py>,
    photos: Vec<Photo>,
    width: Option<i64>,
    delay_ms: f64,
    order: Option<Vec<i64>>,
    colors: i64,
    dither: bool,
    lossy: f64,
    threads: Option<i64>,
    align: Option<AlignTo>,
    even: Option<bool>,
    mode: &str,
) -> PyResult<(Bound<'py, PyBytes>, Option<AlignmentFields>)> {
    let align = match align {
        None => Align::Off,
        Some(AlignTo::ByMode(_)) => Align::ByMode,
        Some(AlignTo::Point(x, y, frame)) => {
            Align::At(Point { x, y, frame: frame.map(|f| index(f, "align frame")).transpose()? })
        }
        Some(AlignTo::Reuse((reference, point, shifts, crop, aspect, name, confidence, gains))) => {
            Align::Reuse(Alignment { reference, point, shifts, crop, aspect, status: status(&name)?, confidence, gains })
        }
    };
    let mode = match mode {
        "normal" => Mode::Normal,
        "loop" => Mode::Loop,
        "shimmy" => Mode::Shimmy,
        _ => return Err(PyValueError::new_err(format!("mode {mode:?} must be one of normal, loop, shimmy"))),
    };
    let order = order.map(|o| o.into_iter().map(|i| index(i, "order")).collect()).transpose()?;
    let options = Options {
        mode,
        width: width.map(|w| index(w, "width")).transpose()?,
        delay_ms,
        order,
        colors: index(colors, "colors")?,
        dither,
        lossy: lossy as f32,
        threads: threads.map(|t| index(t, "threads")).transpose()?,
        align,
        even,
    };
    let sources: Vec<Source> = photos
        .into_iter()
        .map(|p| match p {
            Photo::File(path) => Source::File(path),
            Photo::Pixels(w, h, data, orientation) => Source::Rgb { w, h, data: data.to_vec(), orientation },
        })
        .collect();
    let shot = py.detach(|| encode_shot(&sources, &options))?;
    let alignment = shot.alignment.map(|a| {
        let name = match a.status {
            Status::Aligned => "aligned",
            Status::Moved => "moved",
            Status::None => "none",
        };
        (a.reference, a.point, a.shifts, a.crop, a.aspect, name.to_string(), a.confidence, a.gains)
    });
    Ok((PyBytes::new(py, &shot.gif), alignment))
}

/// The command line; returns the exit code.
#[pyfunction]
fn main(py: Python<'_>, args: Vec<std::ffi::OsString>) -> u8 {
    py.detach(|| crate::cli::run(args))
}

#[pymodule]
fn _giffy(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("MAX_PIXELS", MAX_PIXELS)?;
    m.add_function(wrap_pyfunction!(encode, m)?)?;
    m.add_function(wrap_pyfunction!(main, m)?)
}
