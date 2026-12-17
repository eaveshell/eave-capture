//! Pixels as the compositor wrote them, turned into upright RGBA.

pub use wayland_client::protocol::wl_output::Transform;
pub use wayland_client::protocol::wl_shm::Format;

/// A picture: RGBA, 8 bits a channel, straight alpha, row after row with nothing between them.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}×{})", self.width, self.height)
    }
}

/// The formats [`upright`] reads.
pub(crate) const FORMATS: [Format; 4] = [
    Format::Xrgb8888,
    Format::Xbgr8888,
    Format::Argb8888,
    Format::Abgr8888,
];

/// The `width`×`height` buffer in `bytes`, `stride` bytes a row, as it looks on the screen: the
/// output's `transform` undone. `format` is one of [`FORMATS`], little-endian as in `wl_shm`, with
/// premultiplied alpha.
///
/// # Panics
///
/// If `format` isn't one of them, or `bytes` is shorter than `height` rows.
pub fn upright(
    format: Format,
    transform: Transform,
    width: u32,
    height: u32,
    stride: u32,
    bytes: &[u8],
) -> Image {
    // Where red is in a pixel's four bytes, and whether the fourth is alpha.
    let (red, alpha) = match format {
        Format::Xrgb8888 => (2, false),
        Format::Argb8888 => (2, true),
        Format::Xbgr8888 => (0, false),
        Format::Abgr8888 => (0, true),
        other => panic!("upright can't read {other:?}"),
    };
    // The transform rotated the picture counter-clockwise, after mirroring it if flipped: turn
    // it back clockwise, then mirror it back.
    let (turns, flipped) = match transform {
        Transform::Normal => (0, false),
        Transform::_90 => (1, false),
        Transform::_180 => (2, false),
        Transform::_270 => (3, false),
        Transform::Flipped => (0, true),
        Transform::Flipped90 => (1, true),
        Transform::Flipped180 => (2, true),
        Transform::Flipped270 => (3, true),
        _ => (0, false),
    };
    let (w, h) = (width as usize, height as usize);
    let (out_width, out_height) = if turns % 2 == 1 { (h, w) } else { (w, h) };
    let mut rgba = vec![0; w * h * 4];
    for y in 0..h {
        let row = &bytes[y * stride as usize..][..w * 4];
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            let (mut ux, uy) = match turns {
                0 => (x, y),
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            if flipped {
                ux = out_width - 1 - ux;
            }
            let a = if alpha { pixel[3] } else { 255 };
            let straight = |c: u8| match a {
                0 | 255 => c,
                a => ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8,
            };
            let at = (uy * out_width + ux) * 4;
            rgba[at..at + 4].copy_from_slice(&[
                straight(pixel[red]),
                straight(pixel[1]),
                straight(pixel[2 - red]),
                a,
            ]);
        }
    }
    Image {
        width: out_width as u32,
        height: out_height as u32,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One row of little-endian ARGB/XRGB pixels: B, G, R, A in memory.
    fn bgra(pixels: &[[u8; 4]]) -> Vec<u8> {
        pixels
            .iter()
            .flat_map(|&[r, g, b, a]| [b, g, r, a])
            .collect()
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    #[test]
    fn xrgb_becomes_opaque_rgba() {
        let image = upright(
            Format::Xrgb8888,
            Transform::Normal,
            1,
            1,
            4,
            &bgra(&[[10, 20, 30, 0]]),
        );
        assert_eq!(
            image,
            Image {
                width: 1,
                height: 1,
                rgba: vec![10, 20, 30, 255]
            }
        );
        let image = upright(
            Format::Xbgr8888,
            Transform::Normal,
            1,
            1,
            4,
            &[10, 20, 30, 0],
        );
        assert_eq!(image.rgba, [10, 20, 30, 255]);
    }

    #[test]
    fn argb_keeps_its_alpha() {
        // Half-transparent, premultiplied: straight, it's twice as bright.
        let image = upright(
            Format::Argb8888,
            Transform::Normal,
            1,
            1,
            4,
            &bgra(&[[50, 25, 0, 128]]),
        );
        assert_eq!(image.rgba, [100, 50, 0, 128]);
        let image = upright(
            Format::Abgr8888,
            Transform::Normal,
            1,
            1,
            4,
            &[50, 25, 0, 128],
        );
        assert_eq!(image.rgba, [100, 50, 0, 128]);
        let image = upright(
            Format::Argb8888,
            Transform::Normal,
            1,
            1,
            4,
            &bgra(&[[0, 0, 0, 0]]),
        );
        assert_eq!(image.rgba, [0, 0, 0, 0]);
    }

    #[test]
    fn a_stride_wider_than_the_row_is_skipped() {
        let mut bytes = bgra(&[RED]);
        bytes.extend([9; 4]);
        bytes.extend(bgra(&[BLUE]));
        bytes.extend([9; 4]);
        let image = upright(Format::Xrgb8888, Transform::Normal, 1, 2, 8, &bytes);
        assert_eq!(
            image,
            Image {
                width: 1,
                height: 2,
                rgba: [RED, BLUE].concat()
            }
        );
    }

    #[test]
    fn a_quarter_turn_comes_out_upright() {
        let bytes = bgra(&[RED, BLUE]);
        let image = upright(Format::Xrgb8888, Transform::_90, 2, 1, 8, &bytes);
        assert_eq!(
            image,
            Image {
                width: 1,
                height: 2,
                rgba: [RED, BLUE].concat()
            }
        );
        let image = upright(Format::Xrgb8888, Transform::_270, 2, 1, 8, &bytes);
        assert_eq!(
            image,
            Image {
                width: 1,
                height: 2,
                rgba: [BLUE, RED].concat()
            }
        );
    }

    #[test]
    fn flipped_comes_out_mirrored_back() {
        let bytes = bgra(&[RED, BLUE]);
        let image = upright(Format::Xrgb8888, Transform::Flipped, 2, 1, 8, &bytes);
        assert_eq!(
            image,
            Image {
                width: 2,
                height: 1,
                rgba: [BLUE, RED].concat()
            }
        );
        let image = upright(Format::Xrgb8888, Transform::Flipped180, 2, 1, 8, &bytes);
        assert_eq!(
            image,
            Image {
                width: 2,
                height: 1,
                rgba: [RED, BLUE].concat()
            }
        );
    }
}
