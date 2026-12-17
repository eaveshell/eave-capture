//! Screenshots and screen recording. The item is hidden while idle, so it takes no room on the bar
//! until something is counted down or recorded.

use eave_api::ui::Item;
use eave_api::{Effect, Registry, Task, Widget};
use serde::Deserialize;

pub fn register(registry: &mut Registry) {
    registry.widget::<Capture>("capture");
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where screenshots go.
    dir: String,
    /// Where recordings go.
    recordings_dir: String,
    /// Whether screenshots are also copied to the clipboard.
    clipboard: bool,
    /// Whether the pointer is in screenshots.
    pointer: bool,
    /// Seconds the delayed screenshot counts down.
    delay: u64,
    /// Command that opens a file, `{}` being the file.
    open: String,
    /// Command that shows a file in the file manager; the FileManager1 service when unset.
    reveal: Option<String>,
    /// Command that edits a screenshot, `{}` being the file; no Edit action when unset.
    editor: Option<String>,
    /// What recordings take the sound from.
    audio: Audio,
    /// Frames per second of recordings.
    fps: u32,
    /// Recordings are scaled down to at most this many pixels high.
    max_height: u32,
    /// Whether recordings are encoded by the GPU.
    hardware: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dir: "~/Pictures/Screenshots".into(),
            recordings_dir: "~/Videos/Screencasts".into(),
            clipboard: true,
            pointer: false,
            delay: 5,
            open: "xdg-open {}".into(),
            reveal: None,
            editor: None,
            audio: Audio::None,
            fps: 30,
            max_height: 1080,
            hardware: false,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Audio {
    #[default]
    None,
    Mic,
    System,
}

pub struct Capture {
    #[allow(dead_code)]
    config: Config,
}

#[derive(Debug, Clone)]
pub enum Message {}

impl Widget for Capture {
    type Config = Config;
    type Message = Message;

    fn new(config: Config) -> (Self, Task<Message>) {
        (Self { config }, Task::none())
    }

    fn update(&mut self, message: Message) -> Effect<Message> {
        match message {}
    }

    fn item(&self) -> Item<Message> {
        Item::hidden()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_reads_with_and_without_keys() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.dir, "~/Pictures/Screenshots");
        assert_eq!(config.audio, Audio::None);

        let config: Config = toml::from_str(
            r#"
            dir = "~/media/screenshots"
            recordings_dir = "~/media/screenrecordings"
            reveal = "kitty -o confirm_os_window_close=0 yazi {}"
            audio = "system"
            "#,
        )
        .unwrap();
        assert_eq!(config.dir, "~/media/screenshots");
        assert_eq!(config.recordings_dir, "~/media/screenrecordings");
        assert_eq!(
            config.reveal.as_deref(),
            Some("kitty -o confirm_os_window_close=0 yazi {}")
        );
        assert_eq!(config.audio, Audio::System);
        assert!(config.clipboard);

        assert!(toml::from_str::<Config>("colour = 1").is_err());
    }
}
