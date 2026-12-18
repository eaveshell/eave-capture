//! Taking a screenshot: frozen frames for the picker, the picture picked, then a PNG saved and
//! copied. Everything here runs off the UI thread, the pixel work on tokio's blocking pool.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eave_api::pick::{Frame, Rect};
use eave_api::ui::Pixels;
use eave_grab::{Error, Image, Region, Shot};

/// Every output as it was, for the picker to show and the shot to be cut from.
#[derive(Clone)]
pub struct Frozen {
    pub shots: Arc<Vec<Shot>>,
    /// The same pictures, as the picker takes them.
    pub frames: Vec<Frame>,
}

impl fmt::Debug for Frozen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.shots.iter().map(|shot| &shot.output))
            .finish()
    }
}

/// Every output, frozen, with the pointer in them if `pointer`.
pub async fn freeze(pointer: bool) -> Result<Frozen, Error> {
    let shots = eave_grab::outputs(pointer).await?;
    tokio::task::spawn_blocking(move || frozen(shots))
        .await
        .map_err(|error| Error::Wayland(error.to_string()))
}

/// `shots` with their frames. The pixels are copied, since the picker holds its own.
pub fn frozen(shots: Vec<Shot>) -> Frozen {
    let frames = shots
        .iter()
        .filter_map(|shot| {
            let image = &shot.image;
            let pixels = Pixels::new(image.width, image.height, image.rgba.as_slice())?;
            Some(Frame::new(&shot.output, pixels))
        })
        .collect();
    Frozen {
        shots: Arc::new(shots),
        frames,
    }
}

/// The picker's rectangle as eave-grab takes it: both are logical pixels of the output.
pub fn region(rect: Rect) -> Region {
    Region {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

/// Where a screenshot's picture comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// An output's frozen shot, or the part of it in `region`.
    Frozen {
        shots: Arc<Vec<Shot>>,
        output: String,
        region: Option<Region>,
    },
    /// The same, shot again now: the frozen frames have the pointer and the pick doesn't, or the
    /// other way round.
    Again {
        pointer: bool,
        output: String,
        region: Option<Region>,
    },
    /// A window, shot now.
    Window { address: String, pointer: bool },
    /// The window with focus, shot now.
    ActiveWindow { pointer: bool },
    /// The output with focus, shot once `after` has gone by.
    FocusedOutput { pointer: bool, after: Duration },
}

/// Why there's no screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// Nothing was captured.
    Capture(String),
    /// It was captured, but couldn't be saved in `dir`; `copied` if it's on the clipboard anyway.
    Save {
        dir: PathBuf,
        why: String,
        copied: bool,
    },
}

/// Takes the screenshot from `source`, saves it in `dir` and, if `clipboard`, copies it there too.
pub async fn shoot(source: Source, dir: PathBuf, clipboard: bool) -> Result<PathBuf, Failed> {
    let at = chrono::Local::now();
    let taken = take(source).await?;
    let name = eave_grab::file_name(at, "png");
    tokio::task::spawn_blocking(move || {
        let image = match taken {
            Taken::Cut {
                shots,
                output,
                region,
            } => cut(&shots, &output, region)?,
            Taken::Whole(image) => image,
        };
        store(
            eave_grab::png(&image),
            &dir,
            &name,
            clipboard,
            eave_grab::copy_png,
        )
    })
    .await
    .map_err(|error| Failed::Capture(error.to_string()))?
}

/// What a screenshot is made of, once it's been captured.
enum Taken {
    /// Part of an output, or all of it.
    Cut {
        shots: Arc<Vec<Shot>>,
        output: String,
        region: Option<Region>,
    },
    Whole(Image),
}

/// Captures what `source` says, unless it was already.
async fn take(source: Source) -> Result<Taken, Failed> {
    let failed = |error: Error| Failed::Capture(error.to_string());
    let hyprland =
        |error: std::io::Error| Failed::Capture(format!("Couldn't ask Hyprland: {error}"));
    Ok(match source {
        Source::Frozen {
            shots,
            output,
            region,
        } => Taken::Cut {
            shots,
            output,
            region,
        },
        Source::Again {
            pointer,
            output,
            region,
        } => Taken::Cut {
            shots: Arc::new(eave_grab::outputs(pointer).await.map_err(failed)?),
            output,
            region,
        },
        Source::Window { address, pointer } => {
            Taken::Whole(eave_grab::window(&address, pointer).await.map_err(failed)?)
        }
        Source::ActiveWindow { pointer } => {
            let active: eave_hyprland::types::Client = eave_hyprland::query("activewindow")
                .await
                .map_err(hyprland)?;
            if active.address.is_empty() {
                return Err(Failed::Capture("No window has focus".into()));
            }
            Taken::Whole(
                eave_grab::window(&active.address, pointer)
                    .await
                    .map_err(failed)?,
            )
        }
        Source::FocusedOutput { pointer, after } => {
            eave_api::time::sleep(after).await;
            let monitors: Vec<eave_hyprland::types::Monitor> =
                eave_hyprland::query("monitors").await.map_err(hyprland)?;
            let shots = eave_grab::outputs(pointer).await.map_err(failed)?;
            // The first output if Hyprland says none has focus.
            let output = monitors
                .into_iter()
                .find(|monitor| monitor.focused)
                .map(|monitor| monitor.name)
                .or_else(|| shots.first().map(|shot| shot.output.clone()))
                .unwrap_or_default();
            Taken::Cut {
                shots: Arc::new(shots),
                output,
                region: None,
            }
        }
    })
}

/// The part of `output`'s shot in `region`, or all of it.
pub fn cut(shots: &[Shot], output: &str, region: Option<Region>) -> Result<Image, Failed> {
    let shot = shots
        .iter()
        .find(|shot| shot.output == output)
        .ok_or_else(|| Failed::Capture(format!("{output} wasn't captured")))?;
    match region {
        Some(region) => eave_grab::crop(shot, region)
            .ok_or_else(|| Failed::Capture("The area is off the screen".into())),
        None => Ok(shot.image.clone()),
    }
}

/// Saves `png` in `dir` as `name` and, if `clipboard`, copies it with `copy`, even if it couldn't
/// be saved.
pub fn store(
    png: Vec<u8>,
    dir: &Path,
    name: &str,
    clipboard: bool,
    copy: impl FnOnce(Vec<u8>) -> Result<(), Error>,
) -> Result<PathBuf, Failed> {
    let saved = eave_grab::save(dir, name, &png);
    let copied = clipboard
        && match copy(png) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("eave-capture: can't copy the screenshot: {error}");
                false
            }
        };
    saved.map_err(|error| Failed::Save {
        dir: dir.to_owned(),
        why: error.to_string(),
        copied,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_that_fails_still_copies() {
        // A file where the directory should be: it can't be made.
        let blocked = std::env::temp_dir().join(format!("eave-capture-{}", std::process::id()));
        std::fs::write(&blocked, b"").unwrap();
        let dir = blocked.join("shots");

        let mut copied = None;
        let stored = store(vec![1, 2, 3], &dir, "a.png", true, |png| {
            copied = Some(png);
            Ok(())
        });
        std::fs::remove_file(&blocked).unwrap();

        assert_eq!(copied, Some(vec![1, 2, 3]));
        let Err(Failed::Save {
            dir: at,
            why,
            copied,
        }) = stored
        else {
            panic!("saved: {stored:?}");
        };
        assert_eq!(at, dir);
        assert!(!why.is_empty());
        assert!(copied);
    }

    #[test]
    fn without_the_clipboard_nothing_is_copied() {
        let dir = std::env::temp_dir().join(format!("eave-capture-saved-{}", std::process::id()));
        let stored = store(vec![1], &dir, "a.png", false, |_| panic!("copied"));
        assert_eq!(stored, Ok(dir.join("a.png")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
