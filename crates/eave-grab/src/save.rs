//! Images to PNG files.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

use crate::Image;

/// `image` as a PNG, fast to encode rather than small.
///
/// # Panics
///
/// If `image` is empty or its pixels aren't `width`×`height`.
pub fn png(image: &Image) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().expect("a PNG header for an image");
    writer
        .write_image_data(&image.rgba)
        .expect("an image's pixels as PNG data");
    writer.finish().expect("the end of a PNG in memory");
    bytes
}

/// A file's name after the local time `at`, to the second, like `2026-12-17_21-05-09.png`.
pub fn file_name(at: DateTime<Local>, extension: &str) -> String {
    format!("{}.{extension}", at.format("%Y-%m-%d_%H-%M-%S"))
}

/// `path` with a leading `~` as the home directory.
pub fn expand(path: &str) -> PathBuf {
    let rest = match path.strip_prefix('~') {
        Some("") => Some(""),
        Some(rest) => rest.strip_prefix('/'),
        None => None,
    };
    match (rest, std::env::var_os("HOME")) {
        (Some(""), Some(home)) => PathBuf::from(home),
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Writes `bytes` to a new file `name` in `dir`, making `dir` if it isn't there, and says where.
/// It never replaces a file: if `name` is taken, the first of `<stem>_2.<extension>`,
/// `<stem>_3.<extension>`… that isn't.
pub fn save(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stem = Path::new(name)
        .file_stem()
        .map_or(name.into(), |stem| stem.to_string_lossy());
    let extension = Path::new(name)
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    for number in 1.. {
        let path = match number {
            1 => dir.join(name),
            number => dir.join(format!("{stem}_{number}{extension}")),
        };
        // create_new, so a file that appears between two saves is still never replaced.
        let mut file = match File::options().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        if let Err(error) = file.write_all(bytes) {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        return Ok(path);
    }
    unreachable!("some number's name is free")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    #[test]
    fn a_png_round_trips() {
        let image = Image {
            width: 3,
            height: 2,
            rgba: (0..24).map(|byte| byte * 10).collect(),
        };
        let bytes = png(&image);
        let decoder = ::png::Decoder::new(bytes.as_slice());
        let mut reader = decoder.read_info().unwrap();
        let mut rgba = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut rgba).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(info.color_type, ::png::ColorType::Rgba);
        assert_eq!(info.bit_depth, ::png::BitDepth::Eight);
        assert_eq!(rgba, image.rgba);
    }

    #[test]
    fn names_are_local_time_to_the_second() {
        let at = Local
            .with_ymd_and_hms(2026, 12, 17, 21, 5, 9)
            .unwrap()
            .with_nanosecond(750_000_000)
            .unwrap();
        assert_eq!(file_name(at, "png"), "2026-12-17_21-05-09.png");
    }

    #[test]
    fn tilde_expands_to_home() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(
            expand("~/Pictures/Screenshots"),
            home.join("Pictures/Screenshots")
        );
        assert_eq!(expand("~"), home);
        assert_eq!(expand("/tmp/shots"), PathBuf::from("/tmp/shots"));
        assert_eq!(expand("~other/shots"), PathBuf::from("~other/shots"));
    }

    #[test]
    fn save_creates_the_directory() {
        let root = std::env::temp_dir().join(format!("eave-grab-save-{}", std::process::id()));
        let dir = root.join("Pictures/Screenshots");
        let path = save(&dir, "shot.png", b"picture").unwrap();
        assert_eq!(path, dir.join("shot.png"));
        assert_eq!(std::fs::read(&path).unwrap(), b"picture");
        std::fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn a_name_thats_taken_gets_a_number() {
        let dir = std::env::temp_dir().join(format!("eave-grab-taken-{}", std::process::id()));
        let name = "2026-12-17_21-05-09.png";
        let first = save(&dir, name, b"first").unwrap();
        let second = save(&dir, name, b"second").unwrap();
        let third = save(&dir, name, b"third").unwrap();
        assert_eq!(first, dir.join(name));
        assert_eq!(second, dir.join("2026-12-17_21-05-09_2.png"));
        assert_eq!(third, dir.join("2026-12-17_21-05-09_3.png"));
        assert_eq!(std::fs::read(&first).unwrap(), b"first");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        assert_eq!(std::fs::read(&third).unwrap(), b"third");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
