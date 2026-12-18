//! What every capture shares: a frame copied into a shared-memory buffer, and waiting for frames
//! on a connection with a deadline.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::MemfdFlags;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Dispatch, EventQueue, QueueHandle, WEnum};

use crate::Error;
use crate::image::{FORMATS, Format, Image, Transform, upright};

/// How long the compositor has to send every frame, after which the ones still missing count as
/// failed.
pub(crate) const DEADLINE: Duration = Duration::from_secs(3);

pub(crate) fn wayland(error: impl std::fmt::Display) -> Error {
    Error::Wayland(error.to_string())
}

/// Dispatches `queue` until `waiting` says nothing is, or [`DEADLINE`] passes.
pub(crate) fn dispatch<S>(
    queue: &mut EventQueue<S>,
    state: &mut S,
    waiting: impl Fn(&S) -> bool,
) -> Result<(), Error> {
    let deadline = Instant::now() + DEADLINE;
    while waiting(state) {
        queue.dispatch_pending(state).map_err(wayland)?;
        queue.flush().map_err(wayland)?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        if !waiting(state) {
            break;
        }
        // blocking_dispatch would wait for ever on a frame the compositor never sends: poll the
        // connection ourselves, up to the deadline.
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
    Ok(())
}

/// One capture: the buffer the compositor asks for, and what came of it.
pub(crate) struct Frame {
    /// How the compositor turned the pixels.
    pub transform: Transform,
    /// The rows come bottom up.
    pub y_invert: bool,
    /// The format to capture in, the first of [`FORMATS`] on offer, and the buffer's size and
    /// stride.
    pub format: Option<Format>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    buffer: Option<Buffer>,
    /// What came of the capture, once it's over.
    pub image: Option<Result<Image, Error>>,
}

impl Frame {
    pub fn new() -> Self {
        Self {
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

    /// Whether a buffer has been made for it.
    pub fn copying(&self) -> bool {
        self.buffer.is_some()
    }

    /// Takes `format` if it's one we read and preferred to the one we have.
    pub fn offer(&mut self, format: WEnum<Format>) {
        let rank = |format: Format| FORMATS.iter().position(|&known| known == format);
        if let WEnum::Value(format) = format
            && let Some(new) = rank(format)
            && self.format.and_then(rank).is_none_or(|old| new < old)
        {
            self.format = Some(format);
        }
    }

    /// A wl_shm buffer the compositor would copy into: the one we capture with if its format is
    /// the best on offer yet.
    pub fn shm(&mut self, format: WEnum<Format>, width: u32, height: u32, stride: u32) {
        let before = self.format;
        self.offer(format);
        if self.format != before {
            (self.width, self.height, self.stride) = (width, height, stride);
        }
    }

    /// A buffer to capture into, as the constraints say.
    pub fn buffer<D>(&mut self, shm: &WlShm, qh: &QueueHandle<D>) -> Option<&WlBuffer>
    where
        D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
        let Some(format) = self.format else {
            self.image = Some(Err(Error::Unsupported));
            return None;
        };
        if self.width == 0 || self.height == 0 || self.stride == 0 {
            self.image = Some(Err(Error::Wayland(
                "the compositor asked for a buffer with no size".into(),
            )));
            return None;
        }
        match Buffer::new(shm, qh, format, self.width, self.height, self.stride) {
            Ok(buffer) => Some(&self.buffer.insert(buffer).wl),
            Err(error) => {
                self.image = Some(Err(wayland(error)));
                None
            }
        }
    }

    /// Reads the captured buffer.
    pub fn ready(&mut self) {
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

    pub fn fail(&mut self, error: Error) {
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
    fn new<D>(
        shm: &WlShm,
        qh: &QueueHandle<D>,
        format: Format,
        width: u32,
        height: u32,
        stride: u32,
    ) -> io::Result<Self>
    where
        D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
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
