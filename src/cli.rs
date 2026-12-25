use crate::{Align, Error, Mode, Options, Point, Source, encode_shot};
use lexopt::prelude::*;
use std::ffi::OsString;
use std::path::PathBuf;

const HELP: &str = "\
Make a GIF (or a wiggle GIF) at full size and quality

Usage: giffy OUT.gif PHOTO... [options]

Photos are JPEG or PNG files.

Options:
  --mode MODE             normal: play once, in order; loop: 1-2-3-4-3-2 forever;
                          shimmy: loop, lined up (default)
  --width N               resize to this width (default: keep the photos' size)
  --delay MS              ms per frame (default 100)
  --colors N              at most this many colours, 1 to 256 (default 256)
  --forward               play 1-2-3-4 instead of 1-2-3-4-3-2
  --lossy X               0 = best quality, higher = smaller (default 4)
  --no-dither
  --no-align              leave the frames as shot
  --align-at X Y [FRAME]  point to hold still, as fractions (default: the centre);
                          FRAME = the photo it's seen in, counting from 0
  --no-even               don't even out brightness and colour (it's off with --no-align)
  --threads N             (default: one per core)
  -h, --help
  -V, --version";

enum Command {
    Print(String),
    Make(PathBuf, Vec<Source>, Box<Options>),
}

fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, lexopt::Error> {
    let mut o = Options::default();
    let (mut files, mut forward) = (Vec::<PathBuf>::new(), false);
    let mut p = lexopt::Parser::from_args(args);
    while let Some(arg) = p.next()? {
        match arg {
            Value(file) => files.push(file.into()),
            Long("mode") => {
                o.mode = p.value()?.parse_with(|m| match m {
                    "normal" => Ok(Mode::Normal),
                    "loop" => Ok(Mode::Loop),
                    "shimmy" => Ok(Mode::Shimmy),
                    _ => Err("choose normal, loop or shimmy"),
                })?
            }
            Long("width") => o.width = Some(p.value()?.parse()?),
            Long("delay") => o.delay_ms = p.value()?.parse()?,
            Long("colors") => o.colors = p.value()?.parse()?,
            Long("forward") => forward = true,
            Long("lossy") => o.lossy = p.value()?.parse()?,
            Long("no-dither") => o.dither = false,
            Long("no-align") => o.align = Align::Off,
            Long("align-at") => {
                let (x, y) = (p.value()?.parse()?, p.value()?.parse()?);
                // a photo could follow here instead
                let frame = p
                    .try_raw_args()
                    .and_then(|mut rest| rest.next_if(|a| a.to_str().is_some_and(|a| a.parse::<usize>().is_ok())));
                o.align = Align::At(Point { x, y, frame: frame.map(|f| f.parse()).transpose()? });
            }
            Long("no-even") => o.even = Some(false),
            Long("threads") => o.threads = Some(p.value()?.parse()?),
            Short('h') | Long("help") => return Ok(Command::Print(HELP.into())),
            Short('V') | Long("version") => return Ok(Command::Print(format!("giffy {}", crate::VERSION))),
            _ => return Err(arg.unexpected()),
        }
    }
    if files.len() < 2 {
        return Err("give an output file and at least one photo; --help shows how".into());
    }
    if forward {
        o.order = Some((0..files.len() - 1).collect());
    }
    let out = files.remove(0);
    Ok(Command::Make(out, files.into_iter().map(Source::File).collect(), Box::new(o)))
}

/// The command line, given everything after the program's name. Returns the exit code.
pub fn run(args: impl IntoIterator<Item = OsString>) -> u8 {
    let (out, photos, o) = match parse(args) {
        Ok(Command::Make(out, photos, o)) => (out, photos, o),
        Ok(Command::Print(text)) => {
            println!("{text}");
            return 0;
        }
        Err(e) => {
            eprintln!("giffy: {e}");
            return 2;
        }
    };
    let made = encode_shot(&photos, &o).and_then(|shot| std::fs::write(&out, shot.gif).map_err(|e| Error::Io(out.clone(), e)));
    match made {
        Ok(()) => {
            println!("{}", out.display());
            0
        }
        Err(e) => {
            eprintln!("giffy: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_option_prints_the_library_version() {
        let Ok(Command::Print(text)) = parse(["--version".into()]) else { panic!("--version must print") };
        assert_eq!(text, format!("giffy {}", crate::VERSION));
    }
}
