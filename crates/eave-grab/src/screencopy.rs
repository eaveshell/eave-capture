//! Capturing every output into shared-memory buffers: ext-image-copy-capture, or wlr-screencopy
//! where that's missing. Blocking, on a connection of its own that closes when it returns.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::MemfdFlags;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::backend::WaylandError;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{
    self, ExtImageCopyCaptureFrameV1, FailureReason,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{
    ExtImageCopyCaptureManagerV1, Options,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{
    self, ExtImageCopyCaptureSessionV1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{
    self, ZwlrScreencopyFrameV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

use crate::image::{FORMATS, Format, Image, Transform, upright};
use crate::{Error, Shot};

/// How long the compositor has to send every output, after which the ones still missing count as
/// failed.
const DEADLINE: Duration = Duration::from_secs(3);

/// A shot of every output that has a name, `pointer` painting the pointer in: the ones that came,
/// as [`gather`] says.
pub(crate) fn outputs(pointer: bool) -> Result<Vec<Shot>, Error> {
    let connection = Connection::connect_to_env().map_err(wayland)?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
    let qh = queue.handle();
    let shm = globals
        .bind::<WlShm, _, _>(&qh, 1..=1, ())
        .map_err(|_| Error::Unsupported)?;
    let ext = globals
        .bind::<ExtImageCopyCaptureManagerV1, _, _>(&qh, 1..=1, ())
        .and_then(|manager| {
            let sources =
                globals.bind::<ExtOutputImageCaptureSourceManagerV1, _, _>(&qh, 1..=1, ())?;
            Ok((manager, sources))
        });
    let wlr = globals.bind::<ZwlrScreencopyManagerV1, _, _>(&qh, 1..=3, ());
    if ext.is_err() && wlr.is_err() {
        return Err(Error::Unsupported);
    }
    let xdg = globals
        .bind::<ZxdgOutputManagerV1, _, _>(&qh, 1..=3, ())
        .ok();

    let mut state = State {
        shm,
        outputs: Vec::new(),
    };
    for global in globals.contents().clone_list() {
        if global.interface != WlOutput::interface().name {
            continue;
        }
        let index = state.outputs.len();
        let registry = globals.registry();
        let wl = registry.bind::<WlOutput, _, _>(global.name, global.version.min(4), &qh, index);
        if let Some(xdg) = &xdg {
            xdg.get_xdg_output(&wl, &qh, index);
        }
        state.outputs.push(Output::new(wl));
    }
    // Their names, positions and transforms.
    queue.roundtrip(&mut state).map_err(wayland)?;

    for (index, output) in state.outputs.iter().enumerate() {
        if output.name.is_none() {
            continue;
        }
        match (&ext, &wlr) {
            (Ok((manager, sources)), _) => {
                let source = sources.create_source(&output.wl, &qh, ());
                let options = if pointer {
                    Options::PaintCursors
                } else {
                    Options::empty()
                };
                manager.create_session(&source, options, &qh, index);
            }
            (_, Ok(manager)) => {
                manager.capture_output(pointer.into(), &output.wl, &qh, index);
            }
            _ => unreachable!("one of them is there"),
        }
    }
    let deadline = Instant::now() + DEADLINE;
    while state.outputs.iter().any(Output::waiting) {
        queue.dispatch_pending(&mut state).map_err(wayland)?;
        queue.flush().map_err(wayland)?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        if !state.outputs.iter().any(Output::waiting) {
            break;
        }
        // blocking_dispatch would wait for ever on an output the compositor never sends: poll
        // the connection ourselves, up to the deadline.
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let timeout = Timespec {
            tv_sec: left.as_secs() as _,
            tv_nsec: left.subsec_nanos() as _,
        };
        let mut fds = [PollFd::from_borrowed_fd(
            guard.connection_fd(),
            PollFlags::IN,
        )];
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => {}
            Ok(_) => match guard.read() {
                Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => {
                    result.map_err(wayland)?;
                }
            },
            Err(error) => return Err(wayland(error)),
        }
    }

    gather(
        state
            .outputs
            .into_iter()
            .filter_map(|output| {
                let name = output.name?;
                let shot = output.image.map(|image| {
                    image.map(|image| {
                        // How many pixels a logical one is, or wl_output's whole number without
                        // xdg-output.
                        let scale = match output.logical_width {
                            0 => output.scale as f32,
                            width => image.width as f32 / width as f32,
                        };
                        Shot {
                            output: name.clone(),
                            x: output.x,
                            y: output.y,
                            scale,
                            image,
                        }
                    })
                });
                Some((name, shot))
            })
            .collect(),
    )
}

/// The shots that came, from each named output's capture: `None` if it was still waiting at the
/// deadline. An error only if none came: the most telling one, [`Error::Denied`] (the user can do
/// something about it) over [`Error::Wayland`] (says what went wrong) over [`Error::Unsupported`].
fn gather(captures: Vec<(String, Option<Result<Shot, Error>>)>) -> Result<Vec<Shot>, Error> {
    let mut shots = Vec::new();
    let mut worst: Option<Error> = None;
    for (name, capture) in captures {
        let error = match capture {
            Some(Ok(shot)) => {
                shots.push(shot);
                continue;
            }
            Some(Err(error)) => error,
            None => Error::Wayland(format!(
                "no picture of {name} came in {}s",
                DEADLINE.as_secs()
            )),
        };
        let telling = |error: &Error| match error {
            Error::Unsupported => 0,
            Error::Wayland(_) => 1,
            Error::Denied => 2,
        };
        if worst
            .as_ref()
            .is_none_or(|worst| telling(&error) > telling(worst))
        {
            worst = Some(error);
        }
    }
    match worst {
        Some(error) if shots.is_empty() => Err(error),
        None if shots.is_empty() => Err(Error::Wayland("there are no outputs to capture".into())),
        _ => Ok(shots),
    }
}

fn wayland(error: impl std::fmt::Display) -> Error {
    Error::Wayland(error.to_string())
}

struct State {
    shm: WlShm,
    outputs: Vec<Output>,
}

struct Output {
    wl: WlOutput,
    /// The connector, like `eDP-1`.
    name: Option<String>,
    /// Where it sits, in logical pixels: xdg-output's, or wl_output's.
    x: i32,
    y: i32,
    /// Whether `x` and `y` are xdg-output's, which wl_output's don't replace.
    logical_position: bool,
    /// xdg-output's width in logical pixels; 0 without it.
    logical_width: i32,
    /// wl_output's whole-number scale.
    scale: i32,
    /// How the compositor turned the pixels: wl_output's, or what the capture says.
    transform: Transform,
    /// wlr-screencopy's: the rows come bottom up.
    y_invert: bool,
    /// The format to capture in, the first of [`FORMATS`] on offer, and the buffer's size and
    /// stride.
    format: Option<Format>,
    width: u32,
    height: u32,
    stride: u32,
    buffer: Option<Buffer>,
    /// What came of the capture, once it's over.
    image: Option<Result<Image, Error>>,
}

impl Output {
    fn new(wl: WlOutput) -> Self {
        Self {
            wl,
            name: None,
            x: 0,
            y: 0,
            logical_position: false,
            logical_width: 0,
            scale: 1,
            transform: Transform::Normal,
            y_invert: false,
            format: None,
            width: 0,
            height: 0,
            stride: 0,
            buffer: None,
            image: None,
        }
    }

    /// Has a name, so a capture, that hasn't come yet.
    fn waiting(&self) -> bool {
        self.name.is_some() && self.image.is_none()
    }

    /// Takes `format` if it's one we read and preferred to the one we have.
    fn offer(&mut self, format: WEnum<Format>) {
        let rank = |format: Format| FORMATS.iter().position(|&known| known == format);
        if let WEnum::Value(format) = format
            && let Some(new) = rank(format)
            && self.format.and_then(rank).is_none_or(|old| new < old)
        {
            self.format = Some(format);
        }
    }

    /// A buffer to capture into, as the constraints say.
    fn buffer(&mut self, shm: &WlShm, qh: &QueueHandle<State>) -> Option<&WlBuffer> {
        let Some(format) = self.format else {
            self.image = Some(Err(Error::Unsupported));
            return None;
        };
        match Buffer::new(shm, qh, format, self.width, self.height, self.stride) {
            Ok(buffer) => Some(&self.buffer.insert(buffer).wl),
            Err(error) => {
                self.image = Some(Err(wayland(error)));
                None
            }
        }
    }

    /// Reads the captured buffer.
    fn ready(&mut self) {
        let Some(buffer) = self.buffer.take() else {
            return;
        };
        let mut bytes = vec![0; buffer.size];
        if let Err(error) = buffer.file.read_exact_at(&mut bytes, 0) {
            self.image = Some(Err(wayland(error)));
            return;
        }
        buffer.wl.destroy();
        if self.y_invert {
            let rows: Vec<&[u8]> = bytes.chunks_exact(self.stride as usize).rev().collect();
            bytes = rows.concat();
        }
        let image = upright(
            buffer.format,
            self.transform,
            self.width,
            self.height,
            self.stride,
            &bytes,
        );
        self.image = Some(Ok(image));
    }

    fn fail(&mut self, error: Error) {
        if self.image.is_none() {
            self.image = Some(Err(error));
        }
    }
}

/// A shared-memory buffer, in a memfd we read back.
struct Buffer {
    file: File,
    wl: WlBuffer,
    format: Format,
    size: usize,
}

impl Buffer {
    fn new(
        shm: &WlShm,
        qh: &QueueHandle<State>,
        format: Format,
        width: u32,
        height: u32,
        stride: u32,
    ) -> std::io::Result<Self> {
        let size = stride as usize * height as usize;
        let file = File::from(rustix::fs::memfd_create("eave-grab", MemfdFlags::CLOEXEC)?);
        file.set_len(size as u64)?;
        let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
        let wl = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        pool.destroy();
        Ok(Self {
            file,
            wl,
            format,
            size,
        })
    }
}

impl Dispatch<WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[index];
        match event {
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                if !output.logical_position {
                    (output.x, output.y) = (x, y);
                }
                if let WEnum::Value(transform) = transform {
                    output.transform = transform;
                }
            }
            wl_output::Event::Scale { factor } => output.scale = factor,
            wl_output::Event::Name { name } => output.name = Some(name),
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        &index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[index];
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                (output.x, output.y) = (x, y);
                output.logical_position = true;
            }
            zxdg_output_v1::Event::LogicalSize { width, .. } => output.logical_width = width,
            // For wl_output before version 4.
            zxdg_output_v1::Event::Name { name } => {
                output.name.get_or_insert(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for State {
    fn event(
        state: &mut Self,
        session: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        &index: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[index];
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                (output.width, output.height, output.stride) = (width, height, width * 4);
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => output.offer(format),
            // Constraints can come again later; the first are the ones we capture with.
            ext_image_copy_capture_session_v1::Event::Done
                if output.buffer.is_none() && output.image.is_none() =>
            {
                if let Some(buffer) = output.buffer(&state.shm, qh) {
                    let frame = session.create_frame(qh, index);
                    frame.attach_buffer(buffer);
                    frame.damage_buffer(0, 0, output.width as i32, output.height as i32);
                    frame.capture();
                }
            }
            ext_image_copy_capture_session_v1::Event::Stopped => output.fail(Error::Denied),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        &index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[index];
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform {
                transform: WEnum::Value(transform),
            } => {
                output.transform = transform;
            }
            ext_image_copy_capture_frame_v1::Event::Ready => output.ready(),
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                output.fail(match reason {
                    WEnum::Value(FailureReason::BufferConstraints) => {
                        Error::Wayland("the compositor turned down the buffer".into())
                    }
                    _ => Error::Denied,
                })
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, usize> for State {
    fn event(
        state: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        &index: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[index];
        let copy = match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let before = output.format;
                output.offer(format);
                if output.format != before {
                    (output.width, output.height, output.stride) = (width, height, stride);
                }
                // Before version 3 there's no buffer_done: the one buffer event is all.
                frame.version() < 3
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => true,
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                output.y_invert = flags
                    .into_result()
                    .is_ok_and(|flags| flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert));
                false
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                output.ready();
                false
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                output.fail(Error::Denied);
                false
            }
            _ => false,
        };
        if copy && let Some(buffer) = output.buffer(&state.shm, qh) {
            frame.copy(buffer);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ZxdgOutputManagerV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ZwlrScreencopyManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(output: &str) -> Shot {
        Shot {
            output: output.into(),
            x: 0,
            y: 0,
            scale: 1.0,
            image: Image {
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            },
        }
    }

    #[test]
    fn an_output_that_never_came_doesnt_lose_the_others() {
        let shots = gather(vec![
            ("eDP-1".into(), Some(Ok(shot("eDP-1")))),
            ("HDMI-A-1".into(), None),
            ("DP-1".into(), Some(Err(Error::Denied))),
        ]);
        assert_eq!(shots, Ok(vec![shot("eDP-1")]));
    }

    #[test]
    fn an_output_that_never_came_is_a_failure() {
        let error = gather(vec![("HDMI-A-1".into(), None)]).unwrap_err();
        assert_eq!(
            error,
            Error::Wayland("no picture of HDMI-A-1 came in 3s".into())
        );
    }

    #[test]
    fn with_none_the_most_telling_error_wins() {
        let wayland = || Error::Wayland("broken".into());
        let errors = |errors: Vec<Error>| {
            gather(
                errors
                    .into_iter()
                    .map(|error| (String::new(), Some(Err(error))))
                    .collect(),
            )
        };
        assert_eq!(
            errors(vec![Error::Unsupported, Error::Denied, wayland()]),
            Err(Error::Denied)
        );
        assert_eq!(errors(vec![Error::Unsupported, wayland()]), Err(wayland()));
        assert_eq!(errors(vec![Error::Unsupported]), Err(Error::Unsupported));
        assert!(gather(Vec::new()).is_err());
    }
}
