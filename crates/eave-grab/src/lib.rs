//! Screen capture for eave-capture.
//!
//! Each capture opens a Wayland connection of its own on tokio's blocking pool and closes it when
//! it's done, so nothing stays open between them.

use std::fmt;

mod clipboard;
mod frame;
mod image;
mod record;
mod save;
mod screencopy;
mod window;

pub use clipboard::copy_png;
pub use image::{Format, Image, Region, Transform, crop, upright};
pub use record::{Area, Options, Recording, arguments, available};
pub use save::{expand, file_name, png, save};

/// What an output showed.
#[derive(Debug, Clone, PartialEq)]
pub struct Shot {
    /// The connector, like `eDP-1`: the name Hyprland gives the monitor.
    pub output: String,
    /// The output's top-left corner, in logical pixels across all outputs.
    pub x: i32,
    pub y: i32,
    /// The image's pixels to a logical one.
    pub scale: f32,
    pub image: Image,
}

/// Why a capture didn't happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The compositor offers no screen capture we can use.
    Unsupported,
    /// The compositor turned the capture down.
    Denied,
    /// Talking to the compositor went wrong.
    Wayland(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "This compositor offers no screen capture"),
            Self::Denied => write!(f, "The compositor didn't allow the screen capture"),
            Self::Wayland(error) => write!(f, "Couldn't talk to the compositor: {error}"),
        }
    }
}

impl std::error::Error for Error {}

/// A shot of every output, with the pointer in them if `pointer`.
///
/// An output that fails, goes away or doesn't come within a few seconds (one that's turned off may
/// never) is left out, and the rest still come. It's an error only when none does: the most
/// telling one, [`Error::Denied`] over [`Error::Wayland`] over [`Error::Unsupported`].
pub async fn outputs(pointer: bool) -> Result<Vec<Shot>, Error> {
    tokio::task::spawn_blocking(move || screencopy::outputs(pointer))
        .await
        .map_err(|error| Error::Wayland(error.to_string()))?
}

/// What the window at `address` shows, with the pointer in it if `pointer`: Hyprland only.
/// `address` is Hyprland's, like `0x5d1f2a0`.
///
/// When there's no window at `address`, Hyprland says nothing: it's an [`Error::Wayland`] after
/// a few seconds.
pub async fn window(address: &str, pointer: bool) -> Result<Image, Error> {
    let address = address.to_owned();
    tokio::task::spawn_blocking(move || window::window(&address, pointer))
        .await
        .map_err(|error| Error::Wayland(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "captures the screens of the session it runs in"]
    async fn captures_every_output_on_a_live_session() {
        let monitors: Vec<eave_hyprland::types::Monitor> =
            eave_hyprland::query("monitors").await.unwrap();
        let shots = outputs(false).await.unwrap();
        assert_eq!(shots.len(), monitors.len());
        for monitor in monitors {
            let shot = shots
                .iter()
                .find(|shot| shot.output == monitor.name)
                .unwrap();
            eprintln!(
                "{} at {}, {} ×{}: {:?}",
                shot.output, shot.x, shot.y, shot.scale, shot.image
            );
            assert_eq!((shot.x, shot.y), (monitor.x, monitor.y));
            assert!((shot.scale - monitor.scale).abs() < 1e-3);
            assert_eq!(shot.image.width, monitor.width);
            assert_eq!(shot.image.height, monitor.height);
            assert_eq!(
                shot.image.rgba.len(),
                (monitor.width * monitor.height * 4) as usize
            );
            assert!(
                shot.image
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[3] == 255)
            );
            assert!(
                shot.image
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[..3] != [0, 0, 0])
            );
        }
    }

    #[tokio::test]
    #[ignore = "captures the active window of the session it runs in"]
    async fn captures_the_active_window() {
        let active: eave_hyprland::types::Client =
            eave_hyprland::query("activewindow").await.unwrap();
        let image = window(&active.address, false).await.unwrap();
        eprintln!("{}: {image:?}", active.address);
        assert!(image.width > 0 && image.height > 0);
        assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
        assert!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3] != [0, 0, 0])
        );
    }

    #[tokio::test]
    #[ignore = "captures the screens of the session it runs in"]
    async fn encodes_a_live_shot() {
        let shot = outputs(false).await.unwrap().remove(0);
        let start = std::time::Instant::now();
        let bytes = png(&shot.image);
        eprintln!(
            "{:?} as PNG in {:?}: {} KiB",
            shot.image,
            start.elapsed(),
            bytes.len() / 1024
        );
        assert!(!bytes.is_empty());
    }
}
