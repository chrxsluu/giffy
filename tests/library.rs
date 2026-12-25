use giffy::{Error, Options, Source, encode_shot};
use libjpeg_turbo_rs::{PixelFormat, Subsampling, compress};
use std::path::Path;

const W: usize = 400;
const H: usize = 300;
const EXIF_QUARTER_TURN: &[u8] = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";

fn pixels(shift: usize) -> Vec<u8> {
    let wave = |x: usize, y: usize, k: usize| {
        (((x * k) as f64 / 37.0).sin() * ((y * (4 - k)) as f64 / 29.0).cos() * 120.0 + 128.0) as u8
    };
    (0..W * H).flat_map(|i| [1, 2, 3].map(|k| wave(i % W + shift, i / W, k))).collect()
}

fn jpeg(shift: usize) -> Vec<u8> {
    compress(&pixels(shift), W, H, PixelFormat::Rgb, 90, Subsampling::S420).unwrap()
}

fn turned_jpeg(shift: usize) -> Vec<u8> {
    let plain = jpeg(shift);
    let exif = [b"Exif\0\0", EXIF_QUARTER_TURN].concat();
    let length = (exif.len() as u16 + 2).to_be_bytes();
    [&plain[..2], b"\xff\xe1", &length, &exif, &plain[2..]].concat()
}

fn png(shift: usize) -> Vec<u8> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, W as u32, H as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.write_header().unwrap().write_image_data(&pixels(shift)).unwrap();
    file
}

fn as_files(name: &str, photos: &[Vec<u8>]) -> Vec<Source> {
    let save = |(i, photo): (usize, &Vec<u8>)| {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}{i}"));
        std::fs::write(&path, photo).unwrap();
        Source::File(path)
    };
    photos.iter().enumerate().map(save).collect()
}

#[test]
fn photos_from_memory_give_the_same_gif_as_files() {
    for (name, photo, size) in
        [("jpeg", jpeg as fn(usize) -> Vec<u8>, [W, H]), ("png", png, [W, H]), ("turned", turned_jpeg, [H, W])]
    {
        let photos: Vec<_> = (0..3).map(|i| photo(i * 4)).collect();
        let o = Options { mode: giffy::Mode::Loop, ..Default::default() };
        let from_files = encode_shot(&as_files(name, &photos), &o).unwrap().gif;
        let from_memory = encode_shot(&photos.into_iter().map(Source::Bytes).collect::<Vec<_>>(), &o).unwrap().gif;
        assert!(from_memory == from_files, "{name}");
        assert_eq!([6, 8].map(|at| u16::from_le_bytes([from_memory[at], from_memory[at + 1]]) as usize), size, "{name}");
    }
}

#[test]
fn unreadable_photos_from_memory_are_refused() {
    let cut = |photo: Vec<u8>| photo[..photo.len() / 2].to_vec();
    for (bytes, why) in [
        (vec![], "not a JPEG or PNG photo"),
        (b"GIF89a".to_vec(), "not a JPEG or PNG photo"),
        (b"\xff\xd8\xff".to_vec(), ""),
        (cut(jpeg(0)), ""),
        (cut(png(0)), ""),
    ] {
        match encode_shot(&[Source::Bytes(bytes)], &Options::default()) {
            Err(Error::Photo(message)) => assert!(message.starts_with(why) && !message.starts_with(':'), "{message}"),
            other => panic!("{:?}", other.map(|shot| shot.gif.len())),
        }
    }
}

#[test]
fn version_is_the_one_in_cargo_toml() {
    let line = format!("version = \"{}\"", giffy::VERSION);
    assert!(include_str!("../Cargo.toml").lines().any(|l| l == line));
}
