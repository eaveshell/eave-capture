//! Screenshots and screen recording. The item is hidden while idle, so it takes no room on the bar
//! until something is counted down or recorded.
//!
//! A screenshot freezes every output, asks the host's picker over the frozen frames, cuts the
//! pick out of them (or shoots the window picked), then saves it, copies it and says so in a
//! notification. `update` only decides: it returns [`Job`]s, which [`Capture::run`] turns into
//! the tasks that do the work.

mod command;
mod notify;
mod shot;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use eave_api::pick::{Choice, Mode, Pick, Picked};
use eave_api::ui::{self, Action, Item};
use eave_api::{Effect, Nudge, Registry, Subscription, Task, Widget};
use eave_grab::Error;
use serde::Deserialize;

use command::command;
use shot::{Failed, Frozen, Source};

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
    config: Config,
    /// Whether wf-recorder is there to record with.
    recorder: bool,
    state: State,
    /// The notifications of saved files that are up, by id.
    notified: HashMap<u32, PathBuf>,
}

/// What the widget is doing.
enum State {
    Idle,
    /// Freezing the outputs for the picker.
    Capturing {
        video: bool,
        mode: Mode,
    },
    /// The picker is up over these.
    Picking {
        frozen: Frozen,
    },
    /// Counting down in the item, `left` seconds to go.
    Counting {
        left: u32,
        then: Then,
    },
    #[expect(dead_code, reason = "recording comes with the recorder")]
    Recording,
    /// Taking, saving and copying the screenshot.
    Saving,
}

/// What comes after a countdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    /// A shot of the focused screen.
    Screenshot,
}

/// What can be asked of the widget, from the dormer or `eave action capture <id>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Area,
    Window,
    ActiveWindow,
    Screen,
    ScreenDelayed,
    RecordArea,
    RecordScreen,
    Stop,
}

#[derive(Debug, Clone)]
pub enum Message {
    Act(Act),
    /// The outputs, frozen for the picker.
    Captured(Result<Frozen, Error>),
    Picked(Option<Picked>),
    /// The screenshot, saved there.
    Saved(Result<PathBuf, Failed>),
    /// A second of a countdown went by.
    Tick,
    /// The notification that says the file was saved is up, with this id.
    Notified(u32, PathBuf),
    Signal(notify::Signal),
}

/// The work `update` asks for, besides changing its state.
#[derive(Debug, Clone, PartialEq)]
enum Job {
    /// Freeze every output, for the picker.
    Freeze {
        pointer: bool,
    },
    /// The picker, over the frozen outputs.
    Pick {
        mode: Mode,
        video: bool,
    },
    /// Take a screenshot, save it and copy it.
    Shoot(Source),
    /// Say this screenshot was saved.
    Notify(PathBuf),
    /// Say what went wrong.
    Problem {
        summary: &'static str,
        body: String,
    },
    Nudge(Nudge),
    /// Run a program with these arguments.
    Run((String, Vec<String>)),
    /// Show a file in the file manager.
    ShowInFolder(PathBuf),
    /// Delete the file, and the notification `id` about it.
    Delete {
        id: u32,
        file: PathBuf,
    },
}

/// How long the delayed shot waits once its countdown is gone from the bar, for the island to fold
/// back before the screen is shot.
const SETTLE: Duration = Duration::from_millis(300);

const CAPTURE_FAILED: &str = "Couldn't take a screenshot";
const SAVE_FAILED: &str = "Couldn't save the screenshot";

impl Widget for Capture {
    type Config = Config;
    type Message = Message;

    fn new(config: Config) -> (Self, Task<Message>) {
        (Self::with(config, eave_grab::available()), Task::none())
    }

    fn update(&mut self, message: Message) -> Effect<Message> {
        let jobs = self.step(message);
        jobs.into_iter()
            .fold(Effect::none(), |effect, job| self.run(effect, job))
    }

    fn subscription(&self) -> Subscription<Message> {
        let signals = Subscription::run(notify::signals).map(Message::Signal);
        match self.state {
            State::Counting { .. } => Subscription::batch([
                signals,
                eave_api::time::every(Duration::from_secs(1)).map(|_| Message::Tick),
            ]),
            _ => signals,
        }
    }

    fn item(&self) -> Item<Message> {
        match self.state {
            State::Counting { left, .. } => {
                Item::new(ui::counter(left.into(), 0..=self.delay().into(), ""))
            }
            _ => Item::hidden(),
        }
    }

    fn actions(&self) -> Vec<Action<Message>> {
        let act = |id: &str, title: &str, subtitle: &str, act: Act| {
            ui::action(title, Message::Act(act))
                .id(id)
                .subtitle(subtitle)
                .keywords(["screenshot", "capture"])
        };
        let mut actions = vec![
            act(
                "area",
                "Screenshot an area",
                "Drag over what to keep",
                Act::Area,
            ),
            act(
                "window",
                "Screenshot a window",
                "Click the window",
                Act::Window,
            ),
            act(
                "active-window",
                "Screenshot the active window",
                "The window with focus",
                Act::ActiveWindow,
            ),
            act(
                "screen",
                "Screenshot a screen",
                "Click the screen",
                Act::Screen,
            ),
            act(
                "screen-delayed",
                &format!("Screenshot the screen in {} s", self.delay()),
                "The focused screen, after a countdown",
                Act::ScreenDelayed,
            ),
        ];
        if self.recorder {
            actions.extend([
                act(
                    "record-area",
                    "Record an area",
                    "Drag over what to record",
                    Act::RecordArea,
                )
                .keywords(["video"]),
                act(
                    "record-screen",
                    "Record a screen",
                    "Click the screen",
                    Act::RecordScreen,
                )
                .keywords(["video"]),
            ]);
        }
        actions
    }
}

impl Capture {
    fn with(config: Config, recorder: bool) -> Self {
        Self {
            config,
            recorder,
            state: State::Idle,
            notified: HashMap::new(),
        }
    }

    /// The countdown's seconds.
    fn delay(&self) -> u32 {
        u32::try_from(self.config.delay).unwrap_or(u32::MAX)
    }

    /// What `message` changes, and the work it asks for.
    fn step(&mut self, message: Message) -> Vec<Job> {
        match message {
            Message::Act(act) => self.act(act),
            Message::Captured(captured) => {
                let State::Capturing { video, mode } = self.state else {
                    return Vec::new();
                };
                match captured {
                    Ok(frozen) => {
                        self.state = State::Picking { frozen };
                        vec![Job::Pick { mode, video }]
                    }
                    Err(error) => {
                        self.state = State::Idle;
                        vec![Job::Problem {
                            summary: CAPTURE_FAILED,
                            body: error.to_string(),
                        }]
                    }
                }
            }
            Message::Picked(picked) => {
                let State::Picking { frozen } = std::mem::replace(&mut self.state, State::Idle)
                else {
                    return Vec::new();
                };
                match picked {
                    None => Vec::new(),
                    // Recording isn't here yet: the pick is dropped.
                    Some(Picked { video: true, .. }) => Vec::new(),
                    Some(picked) => {
                        self.state = State::Saving;
                        vec![Job::Shoot(self.source(frozen, picked))]
                    }
                }
            }
            Message::Saved(saved) => {
                if matches!(self.state, State::Saving) {
                    self.state = State::Idle;
                }
                vec![match saved {
                    Ok(file) => Job::Notify(file),
                    Err(Failed::Capture(why)) => Job::Problem {
                        summary: CAPTURE_FAILED,
                        body: why,
                    },
                    Err(Failed::Save { dir, why, copied }) => {
                        let mut body = format!("In {}: {why}", dir.display());
                        if copied {
                            body.push_str("\nIt's on the clipboard.");
                        }
                        Job::Problem {
                            summary: SAVE_FAILED,
                            body,
                        }
                    }
                }]
            }
            Message::Tick => {
                let State::Counting { left, then } = &mut self.state else {
                    return Vec::new();
                };
                *left = left.saturating_sub(1);
                if *left > 0 {
                    return vec![Job::Nudge(Nudge::Down)];
                }
                match then {
                    Then::Screenshot => self.shoot_focused(SETTLE),
                }
            }
            Message::Notified(id, file) => {
                self.notified.insert(id, file);
                Vec::new()
            }
            Message::Signal(signal) => self.signalled(signal),
        }
    }

    fn act(&mut self, act: Act) -> Vec<Job> {
        // One at a time.
        if !matches!(self.state, State::Idle) {
            return Vec::new();
        }
        let pointer = self.config.pointer;
        let mut freeze = |mode, video| {
            self.state = State::Capturing { video, mode };
            vec![Job::Freeze { pointer }]
        };
        match act {
            Act::Area => freeze(Mode::Area, false),
            Act::Window => freeze(Mode::Window, false),
            Act::Screen => freeze(Mode::Screen, false),
            Act::RecordArea => freeze(Mode::Area, true),
            Act::RecordScreen => freeze(Mode::Screen, true),
            Act::ActiveWindow => {
                self.state = State::Saving;
                vec![Job::Shoot(Source::ActiveWindow { pointer })]
            }
            Act::ScreenDelayed => match self.delay() {
                // Nothing was counted on the bar, so nothing to wait for.
                0 => self.shoot_focused(Duration::ZERO),
                left => {
                    self.state = State::Counting {
                        left,
                        then: Then::Screenshot,
                    };
                    Vec::new()
                }
            },
            Act::Stop => Vec::new(),
        }
    }

    fn shoot_focused(&mut self, after: Duration) -> Vec<Job> {
        self.state = State::Saving;
        vec![Job::Shoot(Source::FocusedOutput {
            pointer: self.config.pointer,
            after,
        })]
    }

    /// Where the picture `picked` comes from: the frozen frames, unless they don't have the
    /// pointer as the pick wants it.
    fn source(&self, frozen: Frozen, picked: Picked) -> Source {
        let (output, region) = match picked.choice {
            Choice::Area { output, rect } => (output, Some(shot::region(rect))),
            Choice::Screen { output } => (output, None),
            Choice::Window { address } => {
                return Source::Window {
                    address,
                    pointer: picked.pointer,
                };
            }
        };
        if picked.pointer == self.config.pointer {
            Source::Frozen {
                shots: frozen.shots,
                output,
                region,
            }
        } else {
            Source::Again {
                pointer: picked.pointer,
                output,
                region,
            }
        }
    }

    /// An action picked on one of our notifications, or one of them closing.
    fn signalled(&mut self, signal: notify::Signal) -> Vec<Job> {
        let (id, key) = match signal {
            notify::Signal::Action(id, key) => (id, key),
            notify::Signal::Closed(id) => {
                self.notified.remove(&id);
                return Vec::new();
            }
        };
        let Some(file) = self.notified.get(&id) else {
            return Vec::new();
        };
        let job = match key.as_str() {
            "default" => Job::Run(command(&self.config.open, file)),
            "edit" => match &self.config.editor {
                Some(editor) => Job::Run(command(editor, file)),
                None => return Vec::new(),
            },
            "folder" => match &self.config.reveal {
                Some(reveal) => Job::Run(command(reveal, file)),
                None => Job::ShowInFolder(file.clone()),
            },
            "delete" => {
                let file = self.notified.remove(&id).unwrap_or_default();
                Job::Delete { id, file }
            }
            _ => return Vec::new(),
        };
        vec![job]
    }

    /// `effect` with `job`'s work added.
    fn run(&self, effect: Effect<Message>, job: Job) -> Effect<Message> {
        let task = match job {
            Job::Freeze { pointer } => Task::perform(shot::freeze(pointer), Message::Captured),
            Job::Pick { mode, video } => {
                let State::Picking { frozen } = &self.state else {
                    return effect;
                };
                return effect.pick(
                    Pick::new(mode, Message::Picked)
                        .video(video)
                        .pointer(self.config.pointer)
                        .frames(frozen.frames.clone()),
                );
            }
            Job::Shoot(source) => {
                let dir = eave_grab::expand(&self.config.dir);
                Task::perform(
                    shot::shoot(source, dir, self.config.clipboard),
                    Message::Saved,
                )
            }
            Job::Notify(file) => {
                let editor = self.config.editor.is_some();
                Task::future(async move {
                    match notify::send(notify::Kind::Screenshot, &file, editor).await {
                        Ok(id) => Some(Message::Notified(id, file)),
                        Err(error) => {
                            eprintln!("eave-capture: can't show a notification: {error}");
                            None
                        }
                    }
                })
                .and_then(Task::done)
            }
            Job::Problem { summary, body } => Task::future(async move {
                if let Err(error) = notify::problem(notify::Kind::Screenshot, summary, &body).await
                {
                    eprintln!("eave-capture: {summary} ({body}), and can't say so: {error}");
                }
            })
            .discard(),
            Job::Nudge(nudge) => return effect.nudge(nudge),
            Job::Run((program, arguments)) => command::run(program, arguments),
            Job::ShowInFolder(file) => command::show_in_folder(&file),
            Job::Delete { id, file } => Task::future(async move {
                let removed = tokio::task::spawn_blocking(move || std::fs::remove_file(&file))
                    .await
                    .map_err(std::io::Error::other)
                    .flatten();
                if let Err(error) = removed {
                    eprintln!("eave-capture: can't delete the screenshot: {error}");
                }
                if let Err(error) = notify::close(id).await {
                    eprintln!("eave-capture: can't close a notification: {error}");
                }
            })
            .discard(),
        };
        effect.and_task(task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eave_api::pick::{Choice, Rect};
    use eave_api::ui::{Kind, Node};
    use eave_grab::{Image, Region, Shot};
    use std::sync::Arc;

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

    fn shots() -> Vec<Shot> {
        let image = |width: u32, height: u32| Image {
            width,
            height,
            rgba: (0..width * height * 4).map(|byte| byte as u8).collect(),
        };
        vec![
            Shot {
                output: "eDP-1".into(),
                x: 0,
                y: 0,
                scale: 2.0,
                image: image(4, 4),
            },
            Shot {
                output: "HDMI-A-1".into(),
                x: 2,
                y: 0,
                scale: 1.0,
                image: image(3, 2),
            },
        ]
    }

    fn capture(config: &str) -> Capture {
        Capture::with(toml::from_str(config).unwrap(), true)
    }

    /// A capture that has frozen the outputs and shows the picker.
    fn picking(config: &str) -> (Capture, Arc<Vec<Shot>>) {
        let mut capture = capture(config);
        capture.step(Message::Act(Act::Area));
        let frozen = shot::frozen(shots());
        let shots = frozen.shots.clone();
        capture.step(Message::Captured(Ok(frozen)));
        (capture, shots)
    }

    fn area(pointer: bool) -> Message {
        Message::Picked(Some(Picked {
            choice: Choice::Area {
                output: "eDP-1".into(),
                rect: Rect {
                    x: 0.5,
                    y: 0.5,
                    width: 1.0,
                    height: 1.0,
                },
            },
            video: false,
            pointer,
        }))
    }

    #[test]
    fn an_area_asks_for_a_frozen_pick() {
        let mut capture = capture("pointer = true");
        assert_eq!(
            capture.step(Message::Act(Act::Area)),
            [Job::Freeze { pointer: true }]
        );
        assert!(matches!(
            capture.state,
            State::Capturing {
                video: false,
                mode: Mode::Area
            }
        ));

        let mut effect = capture.update(Message::Captured(Ok(shot::frozen(shots()))));
        let pick = effect.take_pick().expect("a pick");
        assert_eq!(pick.mode(), Mode::Area);
        assert!(!pick.is_video());
        assert!(pick.is_pointer());
        let frames: Vec<_> = pick
            .frames_ref()
            .iter()
            .map(|frame| {
                (
                    frame.output(),
                    frame.pixels().width(),
                    frame.pixels().height(),
                )
            })
            .collect();
        assert_eq!(frames, [("eDP-1", 4, 4), ("HDMI-A-1", 3, 2)]);
        assert!(matches!(pick.answer(None), Message::Picked(None)));
        assert!(matches!(capture.state, State::Picking { .. }));
    }

    #[test]
    fn a_cancelled_pick_goes_back_to_idle_without_a_notification() {
        let (mut capture, _) = picking("");
        assert_eq!(capture.step(Message::Picked(None)), []);
        assert!(matches!(capture.state, State::Idle));
        assert!(capture.item().into_parts().content.is_none());
    }

    #[test]
    fn a_picked_area_is_cropped_from_the_frozen_frame() {
        let (mut capture, shots) = picking("");
        let jobs = capture.step(area(false));
        let region = Region {
            x: 0.5,
            y: 0.5,
            width: 1.0,
            height: 1.0,
        };
        assert_eq!(
            jobs,
            [Job::Shoot(Source::Frozen {
                shots: shots.clone(),
                output: "eDP-1".into(),
                region: Some(region),
            })]
        );
        assert!(matches!(capture.state, State::Saving));

        // The middle 2×2 of the scale-2 output's 4×4 pixels.
        let image = shot::cut(&shots, "eDP-1", Some(region)).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
        let pixel = |x: u32, y: u32| shots[0].image.rgba[((y * 4 + x) * 4) as usize];
        assert_eq!(image.rgba[0], pixel(1, 1));
        assert_eq!(image.rgba[8], pixel(1, 2));

        // With the pointer toggled in the picker, the frozen frames won't do: it's shot again.
        let (mut capture, _) = picking("");
        assert_eq!(
            capture.step(area(true)),
            [Job::Shoot(Source::Again {
                pointer: true,
                output: "eDP-1".into(),
                region: Some(region),
            })]
        );
    }

    #[test]
    fn a_picked_window_is_shot_live() {
        let (mut capture, _) = picking("");
        let jobs = capture.step(Message::Picked(Some(Picked {
            choice: Choice::Window {
                address: "0x5d1f2a0".into(),
            },
            video: false,
            pointer: true,
        })));
        assert_eq!(
            jobs,
            [Job::Shoot(Source::Window {
                address: "0x5d1f2a0".into(),
                pointer: true,
            })]
        );
    }

    #[test]
    fn the_active_window_skips_the_picker() {
        let mut capture = capture("");
        let mut effect = capture.update(Message::Act(Act::ActiveWindow));
        assert!(effect.take_pick().is_none());
        assert_eq!(
            capture.step(Message::Act(Act::ActiveWindow)),
            [],
            "already busy"
        );
        let mut capture = self::capture("");
        assert_eq!(
            capture.step(Message::Act(Act::ActiveWindow)),
            [Job::Shoot(Source::ActiveWindow { pointer: false })]
        );
        assert!(matches!(capture.state, State::Saving));
    }

    #[test]
    fn acts_while_busy_are_ignored() {
        let mut capture = capture("");
        capture.step(Message::Act(Act::Area));
        for act in [
            Act::Area,
            Act::Window,
            Act::ActiveWindow,
            Act::Screen,
            Act::ScreenDelayed,
        ] {
            assert_eq!(capture.step(Message::Act(act)), []);
        }
        assert!(matches!(
            capture.state,
            State::Capturing {
                mode: Mode::Area,
                ..
            }
        ));
    }

    #[test]
    fn a_delayed_shot_counts_down_then_captures() {
        let counter =
            |capture: &Capture| match capture.item().into_parts().content.map(Node::into_kind) {
                Some(Kind::Counter { value, .. }) => Some(value),
                _ => None,
            };
        let mut capture = capture("delay = 2");
        assert_eq!(counter(&capture), None);
        assert_eq!(capture.step(Message::Act(Act::ScreenDelayed)), []);
        assert_eq!(counter(&capture), Some(2));
        assert_eq!(capture.step(Message::Tick), [Job::Nudge(Nudge::Down)]);
        assert_eq!(counter(&capture), Some(1));
        assert_eq!(
            capture.step(Message::Tick),
            [Job::Shoot(Source::FocusedOutput {
                pointer: false,
                after: SETTLE
            })]
        );
        assert_eq!(counter(&capture), None);
        assert!(matches!(capture.state, State::Saving));

        // No delay: at once.
        let mut capture = self::capture("delay = 0");
        assert_eq!(
            capture.step(Message::Act(Act::ScreenDelayed)),
            [Job::Shoot(Source::FocusedOutput {
                pointer: false,
                after: Duration::ZERO
            })]
        );
    }

    #[test]
    fn a_failed_capture_notifies_why() {
        let mut capture = capture("");
        capture.step(Message::Act(Act::Screen));
        assert_eq!(
            capture.step(Message::Captured(Err(Error::Denied))),
            [Job::Problem {
                summary: "Couldn't take a screenshot",
                body: Error::Denied.to_string(),
            }]
        );
        assert!(matches!(capture.state, State::Idle));

        capture.step(Message::Act(Act::ActiveWindow));
        assert_eq!(
            capture.step(Message::Saved(Err(Failed::Capture(
                "No window has focus".into()
            )))),
            [Job::Problem {
                summary: "Couldn't take a screenshot",
                body: "No window has focus".into(),
            }]
        );
        assert!(matches!(capture.state, State::Idle));
    }

    #[test]
    fn a_save_that_fails_still_copies_and_says_where() {
        let mut capture = capture("");
        capture.step(Message::Act(Act::ActiveWindow));
        let jobs = capture.step(Message::Saved(Err(Failed::Save {
            dir: "/home/me/shots".into(),
            why: "Permission denied (os error 13)".into(),
            copied: true,
        })));
        let [Job::Problem { summary, body }] = jobs.as_slice() else {
            panic!("{jobs:?}");
        };
        assert_eq!(*summary, "Couldn't save the screenshot");
        assert!(body.contains("/home/me/shots"), "{body}");
        assert!(body.contains("Permission denied"), "{body}");
        assert!(body.contains("clipboard"), "{body}");
        assert!(matches!(capture.state, State::Idle));
    }

    #[test]
    fn a_saved_shot_is_notified() {
        let mut capture = capture("");
        capture.step(Message::Act(Act::ActiveWindow));
        assert_eq!(
            capture.step(Message::Saved(Ok("/home/me/a.png".into()))),
            [Job::Notify("/home/me/a.png".into())]
        );
        assert!(matches!(capture.state, State::Idle));
    }

    #[test]
    fn recording_actions_hide_without_wf_recorder() {
        let ids = |recorder: bool| -> Vec<String> {
            Capture::with(Config::default(), recorder)
                .actions()
                .iter()
                .map(|action| action.id_str().unwrap().to_owned())
                .collect()
        };
        let screenshots = [
            "area",
            "window",
            "active-window",
            "screen",
            "screen-delayed",
        ];
        assert_eq!(ids(false), screenshots);
        assert_eq!(ids(true)[..5], screenshots);
        assert_eq!(ids(true)[5..], ["record-area", "record-screen"]);
    }

    #[test]
    fn notification_actions_open_reveal_edit_delete() {
        assert_eq!(
            notify::actions(notify::Kind::Screenshot, true),
            [
                ("default", "Open"),
                ("edit", "Edit"),
                ("folder", "Show in folder"),
                ("delete", "Delete"),
            ]
        );
        assert_eq!(
            notify::actions(notify::Kind::Screenshot, false),
            [
                ("default", "Open"),
                ("folder", "Show in folder"),
                ("delete", "Delete"),
            ]
        );

        let file = PathBuf::from("/home/me/a b.png");
        let action = |key: &str| Message::Signal(notify::Signal::Action(7, key.into()));
        let mut capture = capture(r#"editor = "satty --filename {}""#);
        assert_eq!(capture.step(action("default")), [], "not ours yet");
        capture.step(Message::Notified(7, file.clone()));
        assert_eq!(
            capture.step(action("default")),
            [Job::Run(command("xdg-open {}", &file))]
        );
        assert_eq!(
            capture.step(action("edit")),
            [Job::Run(command("satty --filename {}", &file))]
        );
        assert_eq!(
            capture.step(action("folder")),
            [Job::ShowInFolder(file.clone())]
        );
        assert_eq!(
            capture.step(Message::Signal(notify::Signal::Action(8, "delete".into()))),
            [],
            "someone else's"
        );
        assert_eq!(
            capture.step(action("delete")),
            [Job::Delete {
                id: 7,
                file: file.clone()
            }]
        );
        assert_eq!(capture.step(action("default")), [], "gone");

        let mut capture = self::capture(r#"reveal = "yazi {}""#);
        capture.step(Message::Notified(7, file.clone()));
        assert_eq!(capture.step(action("edit")), [], "no editor");
        assert_eq!(
            capture.step(action("folder")),
            [Job::Run(command("yazi {}", &file))]
        );
        capture.step(Message::Signal(notify::Signal::Closed(7)));
        assert_eq!(capture.step(action("folder")), [], "closed");
    }
}
