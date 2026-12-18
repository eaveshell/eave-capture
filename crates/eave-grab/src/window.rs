//! Capturing one window with hyprland-toplevel-export. Blocking, on a connection of its own that
//! closes when it returns.

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};

use self::protocol::hyprland_toplevel_export_frame_v1::{self, HyprlandToplevelExportFrameV1};
use self::protocol::hyprland_toplevel_export_manager_v1::HyprlandToplevelExportManagerV1;
use crate::frame::{DEADLINE, Frame, dispatch, wayland};
use crate::{Error, Image};

/// hyprland-toplevel-export, generated the way wayland-protocols-wlr generates its own.
#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports
)]
#[allow(missing_docs, clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols_wlr::foreign_toplevel::v1::client::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols_wlr::foreign_toplevel::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/hyprland-toplevel-export-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/hyprland-toplevel-export-v1.xml");
}

/// The handle hyprland-toplevel-export knows the window at `address` by: its low 32 bits.
/// `address` is hex, with or without `0x`, as Hyprland writes it.
fn handle(address: &str) -> Option<u32> {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    u64::from_str_radix(hex, 16)
        .ok()
        .map(|address| address as u32)
}

/// What the window at `address` shows, with the pointer in it if `pointer`.
pub(crate) fn window(address: &str, pointer: bool) -> Result<Image, Error> {
    let handle = handle(address)
        .ok_or_else(|| Error::Wayland(format!("{address} isn't a window's address")))?;
    let connection = Connection::connect_to_env().map_err(wayland)?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
    let qh = queue.handle();
    let shm = globals
        .bind::<WlShm, _, _>(&qh, 1..=1, ())
        .map_err(|_| Error::Unsupported)?;
    let manager = globals
        .bind::<HyprlandToplevelExportManagerV1, _, _>(&qh, 1..=1, ())
        .map_err(|_| Error::Unsupported)?;
    let mut state = State {
        shm,
        frame: Frame::new(),
    };
    manager.capture_toplevel(pointer.into(), handle, &qh, ());
    dispatch(&mut queue, &mut state, |state| state.frame.image.is_none())?;
    state.frame.image.unwrap_or_else(|| {
        Err(Error::Wayland(format!(
            "no picture of window {address} came in {}s",
            DEADLINE.as_secs()
        )))
    })
}

struct State {
    shm: WlShm,
    frame: Frame,
}

impl Dispatch<HyprlandToplevelExportFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &HyprlandToplevelExportFrameV1,
        event: hyprland_toplevel_export_frame_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let frame = &mut state.frame;
        match event {
            hyprland_toplevel_export_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => frame.shm(format, width, height, stride),
            hyprland_toplevel_export_frame_v1::Event::BufferDone => {
                // Copy now, not after the window next changes.
                if let Some(buffer) = frame.buffer(&state.shm, qh) {
                    proxy.copy(buffer, 1);
                }
            }
            hyprland_toplevel_export_frame_v1::Event::Flags { flags } => {
                frame.y_invert = flags.into_result().is_ok_and(|flags| {
                    flags.contains(hyprland_toplevel_export_frame_v1::Flags::YInvert)
                });
            }
            // Either way the frame is over, and the protocol asks us to destroy it.
            hyprland_toplevel_export_frame_v1::Event::Ready { .. } => {
                frame.ready();
                proxy.destroy();
            }
            hyprland_toplevel_export_frame_v1::Event::Failed => {
                frame.fail(Error::Denied);
                proxy.destroy();
            }
            _ => {}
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
delegate_noop!(State: HyprlandToplevelExportManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_becomes_its_handle() {
        assert_eq!(handle("0x5d1f2a0"), Some(0x05d1f2a0));
        assert_eq!(handle("5d1f2a0"), Some(0x05d1f2a0));
        assert_eq!(handle("0xaaab036ee0f0"), Some(0x036ee0f0));
        assert_eq!(handle("kitty"), None);
    }
}
