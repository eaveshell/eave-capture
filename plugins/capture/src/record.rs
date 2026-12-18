//! Recording the screen: the area picked, as wf-recorder takes it, and wf-recorder started and
//! stopped off the UI thread.

use std::path::PathBuf;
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
pub struct Recorder(Arc<Mutex<Option<Recording>>>);

/// The same recording, not one like it.
impl PartialEq for Recorder {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Recorder {
    fn take(&self) -> Option<Recording> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Whether wf-recorder exited on its own. Doesn't wait.
    pub fn has_ended(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .is_some_and(Recording::has_ended)
    }

    /// Asks wf-recorder to finish and gives the file, or why there's none.
    pub async fn stop(self) -> Result<PathBuf, String> {
        match self.take() {
            Some(recording) => recording.stop().await.map_err(|error| error.to_string()),
            None => Err("Nothing was recording".into()),
        }
    }

    /// Stops it and deletes what it recorded.
    pub async fn discard(self) {
        let Ok(file) = self.stop().await else {
            return;
        };
        let removed = tokio::task::spawn_blocking(move || std::fs::remove_file(&file))
            .await
            .map_err(std::io::Error::other)
            .flatten();
        if let Err(error) = removed {
            eprintln!("eave-capture: can't delete the cancelled recording: {error}");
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
        Choice::Window { .. } => return Err("A window can't be recorded, only an area".into()),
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
            Target {
                area: Area::Region {
                    x: left as i32,
                    y: top as i32,
                    width: (right - left) as u32,
                    height: (bottom - top) as u32,
                },
                physical_height: (rect.height * shot.scale).round() as u32,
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
    let file = start
        .dir
        .join(eave_grab::file_name(chrono::Local::now(), "mp4"));
    let dir = start.dir.clone();
    tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir))
        .await
        .map_err(std::io::Error::other)
        .flatten()
        .map_err(|error| format!("In {}: {error}", start.dir.display()))?;
    Recording::start(&options, start.physical_height, file)
        .map(|recording| Recorder(Arc::new(Mutex::new(Some(recording)))))
        .map_err(|error| format!("Can't run wf-recorder: {error}"))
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
pub fn elapsed(seconds: u32) -> String {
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
