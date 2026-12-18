//! Recording the screen: the area picked, as wf-recorder takes it, and wf-recorder started and
//! stopped off the UI thread.

use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use eave_api::pick::Choice;
use eave_grab::{Area, Options, Recording, Shot};
use futures_util::StreamExt;
use futures_util::future::{Either, select};

use crate::Audio;

/// A running recording, shared so the messages that carry it stay `Clone`. Empty once it's been
/// stopped.
#[derive(Debug, Clone, Default)]
pub struct Recorder(Arc<Mutex<Option<Running>>>);

#[derive(Debug)]
struct Running {
    recording: Recording,
    /// What it's recording into.
    file: PathBuf,
}

/// The same recording, not one like it.
impl PartialEq for Recorder {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Recorder {
    fn take(&self) -> Option<Running> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Whether wf-recorder exited on its own. Doesn't wait.
    pub fn has_ended(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .is_some_and(|running| running.recording.has_ended())
    }

    /// Asks wf-recorder to finish and gives the file, or why there's none.
    pub async fn stop(self) -> Result<PathBuf, String> {
        match self.take() {
            Some(running) => (running.recording.stop().await).map_err(|error| error.to_string()),
            None => Err("Nothing was recording".into()),
        }
    }

    /// Stops it and deletes what it recorded, whether or not wf-recorder finished it well.
    pub async fn discard(self) {
        let Some(Running { recording, file }) = self.take() else {
            return;
        };
        let _ = recording.stop().await;
        let removed = tokio::task::spawn_blocking(move || std::fs::remove_file(&file))
            .await
            .map_err(std::io::Error::other)
            .flatten();
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("eave-capture: can't delete the cancelled recording: {error}");
            }
            _ => {}
        }
    }
}

/// What a countdown ends in: recording `area`, which is `physical_height` pixels high.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub area: Area,
    pub physical_height: u32,
}

/// The area `choice` names, in `shots`' outputs. An area is picked in its output's logical pixels,
/// and wf-recorder takes them across all outputs, rounded to whole ones.
pub fn target(shots: &[Shot], choice: Choice) -> Result<Target, String> {
    let output = match &choice {
        Choice::Area { output, .. } | Choice::Screen { output } => output,
        Choice::Window { .. } => {
            return Err("Recording a window isn't possible yet: pick an area or the screen".into());
        }
    };
    let shot = shots
        .iter()
        .find(|shot| &shot.output == output)
        .ok_or_else(|| format!("{output} wasn't captured"))?;
    Ok(match choice {
        Choice::Area { rect, .. } => {
            let left = (shot.x as f32 + rect.x).round();
            let top = (shot.y as f32 + rect.y).round();
            let right = (shot.x as f32 + rect.x + rect.width).round();
            let bottom = (shot.y as f32 + rect.y + rect.height).round();
            let (width, height) = ((right - left) as u32, (bottom - top) as u32);
            if width == 0 || height == 0 {
                return Err("The area is too small to record".into());
            }
            Target {
                area: Area::Region {
                    x: left as i32,
                    y: top as i32,
                    width,
                    height,
                },
                // Of the region wf-recorder gets.
                physical_height: (height as f32 * shot.scale).round() as u32,
            }
        }
        _ => Target {
            area: Area::Output(shot.output.clone()),
            physical_height: shot.image.height,
        },
    })
}

/// A recording to start, its sound still to be found.
#[derive(Debug, Clone, PartialEq)]
pub struct Start {
    pub options: Options,
    pub physical_height: u32,
    pub audio: Audio,
    /// Where it's saved.
    pub dir: PathBuf,
    /// How long to wait first, for the countdown to leave the bar.
    pub after: Duration,
}

/// How long to wait for the audio server before recording without sound.
const PULSE_WAIT: Duration = Duration::from_secs(2);

/// Starts wf-recorder on `start`, into a file named after the time.
pub async fn start(start: Start) -> Result<Recorder, String> {
    eave_api::time::sleep(start.after).await;
    let mut options = start.options;
    options.audio = device(start.audio).await;
    let name = eave_grab::file_name(chrono::Local::now(), "mp4");
    let dir = start.dir.clone();
    let file = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        Ok(unused(&dir, &name))
    })
    .await
    .map_err(std::io::Error::other)
    .flatten()
    .map_err(|error| format!("In {}: {error}", start.dir.display()))?;
    // Here on the runtime's worker, not in the blocking task above: wf-recorder is interrupted
    // when the thread that started it exits.
    let recording = Recording::start(&options, start.physical_height, file.clone())
        .map_err(|error| format!("Can't run wf-recorder: {error}"))?;
    Ok(Recorder(Arc::new(Mutex::new(Some(Running {
        recording,
        file,
    })))))
}

/// The first of `name`, `name_2`, `name_3`… that isn't in `dir` yet: wf-recorder would ask before
/// writing over one.
fn unused(dir: &Path, name: &str) -> PathBuf {
    let name = Path::new(name);
    let stem = name.file_stem().unwrap_or_default().to_string_lossy();
    let extension = name
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|number| match number {
            1 => dir.join(name),
            number => dir.join(format!("{stem}_{number}{extension}")),
        })
        .find(|file| !file.exists())
        .expect("a free name")
}

/// The device to record sound from, asked of the audio server once. None without one.
async fn device(audio: Audio) -> Option<String> {
    if audio == Audio::None {
        return None;
    }
    let mut watch = eave_pulse::watch();
    let first = pin!(watch.next());
    let wait = pin!(eave_api::time::sleep(PULSE_WAIT));
    match select(first, wait).await {
        Either::Left((Some(reading), _)) => device_of(audio, &reading),
        _ => {
            eprintln!("eave-capture: no audio server, recording without sound");
            None
        }
    }
}

/// The device `audio` means: the default microphone, or what the default speakers play, by their
/// monitor.
fn device_of(audio: Audio, devices: &eave_pulse::Audio) -> Option<String> {
    match audio {
        Audio::None => None,
        Audio::Mic => devices.default_source().map(|source| source.name.clone()),
        Audio::System => devices
            .default_sink()
            .map(|sink| format!("{}.monitor", sink.name)),
    }
}

/// `seconds` as `m:ss`.
pub fn elapsed(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eave_pulse::{Device, Direction};

    fn device(name: &str, direction: Direction) -> Device {
        let mut device = eave_pulse::test_device(50);
        device.name = name.into();
        device.direction = direction;
        device
    }

    #[test]
    fn a_recording_never_writes_over_a_file() {
        let dir = std::env::temp_dir().join(format!("eave-capture-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = "2026-12-18_10-00-00.mp4";
        assert_eq!(unused(&dir, name), dir.join(name));
        std::fs::write(dir.join(name), b"").unwrap();
        assert_eq!(unused(&dir, name), dir.join("2026-12-18_10-00-00_2.mp4"));
        std::fs::write(dir.join("2026-12-18_10-00-00_2.mp4"), b"").unwrap();
        assert_eq!(unused(&dir, name), dir.join("2026-12-18_10-00-00_3.mp4"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn system_audio_records_the_default_sinks_monitor() {
        let audio = eave_pulse::Audio {
            sinks: vec![
                device("alsa_output.hdmi", Direction::Output),
                device("alsa_output.speakers", Direction::Output),
            ],
            sources: vec![device("alsa_input.mic", Direction::Input)],
            default_sink: Some(1),
            default_source: Some(0),
        };
        assert_eq!(
            device_of(Audio::System, &audio).as_deref(),
            Some("alsa_output.speakers.monitor")
        );
        assert_eq!(
            device_of(Audio::Mic, &audio).as_deref(),
            Some("alsa_input.mic")
        );
        assert_eq!(device_of(Audio::None, &audio), None);
        assert_eq!(
            device_of(Audio::System, &eave_pulse::Audio::default()),
            None,
            "no default sink"
        );
    }
}
