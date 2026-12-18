//! Screen recordings, by wf-recorder.
//!
//! wf-recorder does the capturing and encoding in a process of its own, so the bar carries no video
//! code. It finishes its file when it's sent SIGINT.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process, set_parent_process_death_signal};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

pub(crate) const PROGRAM: &str = "wf-recorder";

/// What to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Area {
    /// A whole output, by its connector name, like `eDP-1`.
    Output(String),
    /// A part of the screen, in logical pixels across all outputs.
    Region {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub area: Area,
    /// The audio device to record along, if any. Empty is none.
    pub audio: Option<String>,
    pub fps: u32,
    /// Scales the video down to this height when the area is taller, in pixels. 0 never scales.
    pub max_height: u32,
    /// Encodes on the GPU, over VA-API.
    pub hardware: bool,
}

/// wf-recorder's arguments for recording `options` into `file`. `physical_height` is the area's
/// height in pixels, which is what `max_height` is compared against.
pub fn arguments(options: &Options, physical_height: u32, file: &Path) -> Vec<String> {
    let mut arguments = Vec::new();
    match &options.area {
        Area::Output(name) => arguments.extend(["-o".to_owned(), name.clone()]),
        Area::Region {
            x,
            y,
            width,
            height,
        } => arguments.extend(["-g".to_owned(), format!("{x},{y} {width}x{height}")]),
    }
    arguments.extend([
        "-f".to_owned(),
        file.to_string_lossy().into_owned(),
        "-r".to_owned(),
        options.fps.to_string(),
    ]);
    if let Some(device) = options.audio.as_ref().filter(|device| !device.is_empty()) {
        arguments.push(format!("--audio={device}"));
    }
    if options.hardware {
        arguments.extend(["-c", "h264_vaapi", "-d", "/dev/dri/renderD128"].map(str::to_owned));
    } else {
        arguments
            .extend(["-c", "libx264", "-p", "preset=ultrafast", "-p", "crf=23"].map(str::to_owned));
    }
    if options.max_height > 0 && physical_height > options.max_height {
        // The VA-API encoder takes frames on the GPU, which only a VA-API filter can scale.
        let filter = if options.hardware {
            format!("scale_vaapi=w=-2:h={}:format=nv12", options.max_height)
        } else {
            format!("scale=-2:{}", options.max_height)
        };
        arguments.extend(["-F".to_owned(), filter]);
    }
    arguments
}

/// Whether `wf-recorder` is on `PATH`. It isn't run.
pub fn available() -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            dir.join(PROGRAM)
                .metadata()
                .is_ok_and(|meta| meta.is_file())
        })
    })
}

/// A running wf-recorder. Dropping it asks wf-recorder to finish, without waiting for it.
#[derive(Debug)]
pub struct Recording {
    child: Child,
    file: PathBuf,
    /// The end of what wf-recorder said on stderr, once it closes it.
    stderr: JoinHandle<String>,
}

/// How much of wf-recorder's stderr is kept for an error: the end of it.
const STDERR_TAIL: usize = 2048;

/// How long to wait for stderr to close after wf-recorder has exited: something it started may
/// hold it open.
const STDERR_WAIT: Duration = Duration::from_secs(1);

/// How long wf-recorder gets to finish its file once it's asked to, before it's killed.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Reads `stderr` to its end and keeps the last [`STDERR_TAIL`] bytes of it.
async fn tail(mut stderr: impl AsyncReadExt + Unpin) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0; 1024];
    while let Ok(read) = stderr.read(&mut chunk).await
        && read > 0
    {
        kept.extend_from_slice(&chunk[..read]);
        if kept.len() > STDERR_TAIL {
            kept.drain(..kept.len() - STDERR_TAIL);
        }
    }
    String::from_utf8_lossy(&kept).trim().to_owned()
}

impl Recording {
    /// Starts recording into `file`. Needs a tokio runtime, and is to be called on one of its
    /// workers, never in `spawn_blocking`: wf-recorder is sent SIGINT when the thread that started
    /// it exits, which is meant to be when the bar does, and a blocking thread exits once it's been
    /// idle a while.
    pub fn start(options: &Options, physical_height: u32, file: PathBuf) -> io::Result<Self> {
        Self::start_with(Path::new(PROGRAM), options, physical_height, file)
    }

    pub(crate) fn start_with(
        program: &Path,
        options: &Options,
        physical_height: u32,
        file: PathBuf,
    ) -> io::Result<Self> {
        let mut command = Command::new(program);
        command
            .args(arguments(options, physical_height, &file))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // SAFETY: the closure runs in the forked child before exec, and only makes a system call,
        // which allocates nothing and takes no lock.
        unsafe {
            command.pre_exec(|| {
                // If the bar goes, wf-recorder finishes its file rather than recording on.
                set_parent_process_death_signal(Some(Signal::INT)).map_err(io::Error::from)
            });
        }
        let mut child = command.spawn()?;
        let stderr = child.stderr.take().expect("stderr is piped");
        Ok(Self {
            child,
            file,
            stderr: tokio::spawn(tail(stderr)),
        })
    }

    /// Whether wf-recorder has exited on its own, which it does when it can't record. Doesn't wait.
    pub fn has_ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Asks wf-recorder to finish, waits until it has, and gives the file. An error, with what
    /// wf-recorder said last, if it exited with a failure or left no file, or didn't finish within
    /// [`STOP_WAIT`], when it's killed.
    pub async fn stop(self) -> io::Result<PathBuf> {
        self.stop_within(STOP_WAIT).await
    }

    async fn stop_within(mut self, deadline: Duration) -> io::Result<PathBuf> {
        self.interrupt();
        let Ok(status) = tokio::time::timeout(deadline, self.child.wait()).await else {
            let _ = self.child.kill().await;
            return Err(self.failure("wf-recorder didn't finish".to_owned()).await);
        };
        let status = status?;
        if status.success() && self.file.exists() {
            return Ok(self.file.clone());
        }
        let message = if status.success() {
            "wf-recorder finished without a file".to_owned()
        } else {
            format!("wf-recorder failed ({status})")
        };
        Err(self.failure(message).await)
    }

    /// An error saying `message`, and what wf-recorder said last.
    async fn failure(&mut self, message: String) -> io::Error {
        let said = tokio::time::timeout(STDERR_WAIT, &mut self.stderr)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        if said.is_empty() {
            io::Error::other(message)
        } else {
            io::Error::other(format!("{message}: {said}"))
        }
    }

    /// SIGINT, if it's still running (`id` is gone once it's been waited for).
    fn interrupt(&self) {
        if let Some(pid) = self.child.id().and_then(|id| Pid::from_raw(id as i32)) {
            let _ = kill_process(pid, Signal::INT);
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.interrupt();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn options(area: Area) -> Options {
        Options {
            area,
            audio: None,
            fps: 30,
            max_height: 1080,
            hardware: false,
        }
    }

    fn region() -> Area {
        Area::Region {
            x: -100,
            y: 20,
            width: 640,
            height: 480,
        }
    }

    fn args(options: &Options, physical_height: u32) -> Vec<String> {
        arguments(options, physical_height, Path::new("/tmp/a.mp4"))
    }

    fn has(arguments: &[String], pair: &[&str]) -> bool {
        arguments.windows(pair.len()).any(|window| window == pair)
    }

    #[test]
    fn a_region_records_with_its_geometry() {
        let arguments = args(&options(region()), 480);
        assert!(has(&arguments, &["-g", "-100,20 640x480"]));
        assert!(has(&arguments, &["-f", "/tmp/a.mp4"]));
        assert!(has(&arguments, &["-r", "30"]));
        assert!(!arguments.contains(&"-o".to_owned()));
    }

    #[test]
    fn an_output_records_by_name() {
        let arguments = args(&options(Area::Output("eDP-1".into())), 1080);
        assert!(has(&arguments, &["-o", "eDP-1"]));
        assert!(!arguments.contains(&"-g".to_owned()));
    }

    #[test]
    fn audio_names_its_device() {
        let mut options = options(region());
        assert!(!args(&options, 480).iter().any(|a| a.starts_with("--audio")));
        options.audio = Some("alsa_output.monitor".into());
        assert!(args(&options, 480).contains(&"--audio=alsa_output.monitor".to_owned()));
    }

    #[test]
    fn hardware_uses_vaapi_and_software_x264() {
        let mut options = options(region());
        let software = args(&options, 480);
        assert!(has(
            &software,
            &["-c", "libx264", "-p", "preset=ultrafast", "-p", "crf=23"]
        ));
        assert!(!software.contains(&"-d".to_owned()));
        options.hardware = true;
        let hardware = args(&options, 480);
        assert!(has(
            &hardware,
            &["-c", "h264_vaapi", "-d", "/dev/dri/renderD128"]
        ));
        assert!(!hardware.contains(&"libx264".to_owned()));
    }

    #[test]
    fn tall_screens_are_scaled_to_max_height_and_short_ones_not() {
        let options = options(Area::Output("DP-1".into()));
        assert!(has(&args(&options, 2160), &["-F", "scale=-2:1080"]));
        assert!(!args(&options, 1080).contains(&"-F".to_owned()));
        assert!(!args(&options, 720).contains(&"-F".to_owned()));
    }

    #[test]
    fn zero_max_height_never_scales() {
        let mut options = options(Area::Output("DP-1".into()));
        options.max_height = 0;
        assert!(!args(&options, 4320).contains(&"-F".to_owned()));
    }

    fn fake() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-recorder")
    }

    /// A recorder script of the test's own, that doesn't wait for SIGINT.
    fn script(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch(name).with_file_name("recorder");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eave-grab-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("out.mp4")
    }

    /// Waits for the fake to have started: a SIGINT before it traps would just kill it.
    async fn until(file: &Path, content: &str) {
        for _ in 0..200 {
            if std::fs::read_to_string(file).is_ok_and(|text| text.trim() == content) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{} never said {content}", file.display());
    }

    #[test]
    fn hardware_scales_with_a_vaapi_filter() {
        let mut options = options(Area::Output("DP-1".into()));
        options.hardware = true;
        assert!(has(
            &args(&options, 2160),
            &["-F", "scale_vaapi=w=-2:h=1080:format=nv12"]
        ));
        assert!(!args(&options, 1080).contains(&"-F".to_owned()));
    }

    #[test]
    fn an_empty_audio_device_is_no_audio() {
        let mut options = options(region());
        options.audio = Some(String::new());
        assert!(!args(&options, 480).iter().any(|a| a.starts_with("--audio")));
    }

    #[tokio::test]
    async fn a_failed_recorder_is_an_error_with_what_it_said() {
        let program = script("fail", "echo 'no such output' >&2\nexit 1");
        let file = scratch("fail");
        let mut recording = Recording::start_with(&program, &options(region()), 480, file).unwrap();
        while !recording.has_ended() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let error = recording.stop().await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("no such output"), "{message}");
        assert!(message.contains("exit status: 1"), "{message}");
    }

    #[tokio::test]
    async fn a_recorder_that_wrote_nothing_is_an_error() {
        let program = script("empty", "exit 0");
        let file = scratch("empty");
        let _ = std::fs::remove_file(&file);
        let recording = Recording::start_with(&program, &options(region()), 480, file).unwrap();
        assert!(recording.stop().await.is_err());
    }

    #[tokio::test]
    async fn a_recorder_that_exited_on_its_own_has_ended() {
        let program = script("ends", "exit 1");
        let mut recording =
            Recording::start_with(&program, &options(region()), 480, scratch("ends")).unwrap();
        for _ in 0..200 {
            if recording.has_ended() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never ended");
    }

    #[tokio::test]
    async fn a_running_recorder_has_not_ended() {
        let file = scratch("running");
        let mut recording =
            Recording::start_with(&fake(), &options(region()), 480, file.clone()).unwrap();
        until(&file, "recording").await;
        assert!(!recording.has_ended());
        recording.stop().await.unwrap();
    }

    #[tokio::test]
    async fn stop_sends_sigint_and_returns_the_file() {
        let file = scratch("stop");
        let recording =
            Recording::start_with(&fake(), &options(region()), 480, file.clone()).unwrap();
        until(&file, "recording").await;
        let done = recording.stop().await.unwrap();
        assert_eq!(done, file);
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), "finished");
    }

    #[tokio::test]
    async fn a_recorder_that_ignores_sigint_is_killed_and_an_error() {
        let file = scratch("stuck");
        let program = script(
            "stuck",
            &format!(
                "trap '' INT\necho 'still encoding' >&2\necho recording > '{}'\n\
                 while :; do sleep 0.05; done",
                file.display()
            ),
        );
        let recording =
            Recording::start_with(&program, &options(region()), 480, file.clone()).unwrap();
        until(&file, "recording").await;
        let pid = Pid::from_raw(recording.child.id().unwrap() as i32).unwrap();
        let error = recording
            .stop_within(Duration::from_millis(200))
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("wf-recorder didn't finish"), "{message}");
        assert!(message.contains("still encoding"), "{message}");
        // Killed, and reaped: there's no such process left.
        assert!(rustix::process::test_kill_process(pid).is_err());
    }

    #[test]
    fn wf_recorder_is_interrupted_when_the_thread_that_started_it_exits() {
        let file = scratch("orphan");
        let started = file.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let recording =
                    Recording::start_with(&fake(), &options(region()), 480, started.clone())
                        .unwrap();
                until(&started, "recording").await;
                // Not dropped: that would interrupt it itself.
                std::mem::forget(recording);
            });
        })
        .join()
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(until(&file, "finished"));
    }

    #[tokio::test]
    async fn dropping_a_recording_sends_sigint() {
        let file = scratch("drop");
        let recording =
            Recording::start_with(&fake(), &options(region()), 480, file.clone()).unwrap();
        until(&file, "recording").await;
        drop(recording);
        until(&file, "finished").await;
    }
}
