//! Fast wiggle GIFs that keep the photos' full size and quality.
//!
//! ```no_run
//! let photos: Vec<_> = (1..=4).map(|i| giffy::Source::File(format!("lens{i}.jpg").into())).collect();
//! let shot = giffy::encode_shot(&photos, &giffy::Options { width: Some(1080), ..Default::default() })?;
//! std::fs::write("shot.gif", shot.gif)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
mod align;
#[cfg(target_arch = "x86_64")]
mod avx2;
pub mod cli;
mod core;
mod crowded;
mod encoder;
mod error;
mod frame;
mod image;
mod jpeg;
mod pipeline;
#[cfg(feature = "python")]
mod python;

/// Runs the same loop compiled for newer chips where that helps and the chip has what it takes.
macro_rules! fast {
    ($loop:expr) => {{
        #[cfg(target_arch = "x86_64")]
        if crate::avx2::is_here() {
            return unsafe { crate::avx2::allowing_avx2($loop) };
        }
        #[allow(clippy::redundant_closure_call)]
        ($loop)()
    }};
}
pub(crate) use fast;

pub use align::{Alignment, Point, Status};
pub use error::{Error, Res};
pub use image::{MAX_PIXELS, Source};
pub use pipeline::{Align, Mode, Options, Shot, encode_shot, wiggle_order};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
