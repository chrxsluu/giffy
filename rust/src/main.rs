use giffy_rs::pipeline::{Mode, Options, encode};
use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

const USAGE: &str = "giffy-rs OUT.gif PHOTO.jpg... [--mode normal|loop|shimmy] [--width N] [--delay MS] [--lossy X] [--threads N] [--bench RUNS]";

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut o = Options { mode: Mode::Shimmy, width: None, delay_ms: 100, lossy: 4.0, threads: cores.min(4) };
    let (mut paths, mut bench) = (Vec::<PathBuf>::new(), 0);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if !a.starts_with("--") {
            paths.push(a.into());
            continue;
        }
        let v = args.next().ok_or(USAGE)?;
        match &a[..] {
            "--mode" => o.mode = match &v[..] { "normal" => Mode::Normal, "loop" => Mode::Loop, "shimmy" => Mode::Shimmy, _ => return Err(USAGE.into()) },
            "--width" => o.width = Some(v.parse::<u16>()?.max(1).into()),
            "--delay" => o.delay_ms = v.parse()?,
            "--lossy" => o.lossy = v.parse::<f32>().ok().filter(|l| (0.0..=255.0).contains(l)).ok_or("lossy must be 0..255")?,
            "--threads" => o.threads = v.parse::<usize>()?.max(1),
            "--bench" => bench = v.parse()?,
            _ => return Err(USAGE.into()),
        }
    }
    if paths.len() < 2 {
        return Err(USAGE.into());
    }
    let out = paths.remove(0);
    std::fs::write(&out, encode(&paths, &o)?)?;
    for _ in 0..bench {
        let t = Instant::now();
        std::fs::write(&out, encode(&paths, &o)?)?;
        println!("{:.3}", t.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(())
}
