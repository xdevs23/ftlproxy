// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Write};
use std::os::fd::AsFd;
use std::{error, fmt};

use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{
    Connection, Dispatch, DispatchError, QueueHandle, WEnum, delegate_dispatch, delegate_noop,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use super::Event;
use crate::scene::{Position, Size, State};
use crate::shm;
use crate::wayland::{ConnectionError, Registry};

const SIZE_CHOSEN_BY_CLIENT: Size = Size {
    width: 320,
    height: 240,
};

const XRGB8888_PIXEL_BYTES: i32 = 4;

pub(crate) fn run() -> Result<(), ClientError> {
    let connection = Connection::connect_to_env().map_err(ConnectionError::Connect)?;
    let (globals, mut queue) =
        registry_queue_init::<Window>(&connection).map_err(ConnectionError::Globals)?;
    let qh = queue.handle();
    let bind = ConnectionError::Bind;
    let compositor: wl_compositor::WlCompositor = globals
        .bind(&qh, wl_surface::REQ_DAMAGE_BUFFER_SINCE..=6, ())
        .map_err(bind)?;
    let wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).map_err(bind)?;
    let _seat_that_sends_capabilities: wl_seat::WlSeat =
        globals.bind(&qh, 1..=7, ()).map_err(bind)?;
    let mut window = Window {
        shm: globals.bind(&qh, 1..=1, ()).map_err(bind)?,
        surface: compositor.create_surface(&qh, ()),
        size: None,
        state: State::default(),
        pointer_at: None,
        keyboard: None,
        pointer: None,
        closed: false,
        failed: None,
    };
    let toplevel = wm_base
        .get_xdg_surface(&window.surface, &qh, ())
        .get_toplevel(&qh, ());
    toplevel.set_app_id(env!("CARGO_PKG_NAME").into());
    request_first_configure(&window.surface);
    while !window.closed {
        match queue.blocking_dispatch(&mut window) {
            Ok(_dispatched) => {}
            Err(error) if ended_by_compositor(&error) => return Ok(()),
            Err(error) => return Err(ConnectionError::Dispatch(error).into()),
        }
        if let Some(failed) = window.failed.take() {
            return Err(failed);
        }
    }
    Ok(())
}

fn request_first_configure(surface: &wl_surface::WlSurface) {
    surface.commit();
}

fn destroy_pool_whose_buffer_keeps_its_memory(pool: &wl_shm_pool::WlShmPool) {
    pool.destroy();
}

fn hide_cursor(pointer: &wl_pointer::WlPointer, enter_serial: u32) {
    pointer.set_cursor(enter_serial, None, 0, 0);
}

fn ended_by_compositor(error: &DispatchError) -> bool {
    matches!(
        error,
        DispatchError::Backend(WaylandError::Io(error))
            if matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset)
    )
}

struct Window {
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    size: Option<Size>,
    state: State,
    pointer_at: Option<Position>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    closed: bool,
    failed: Option<ClientError>,
}

impl Window {
    fn draw(&mut self, qh: &QueueHandle<Window>) {
        if let Err(error) = self.commit_frame(qh) {
            self.failed = Some(ClientError::Draw(error));
        }
    }

    fn commit_frame(&self, qh: &QueueHandle<Window>) -> io::Result<()> {
        let size = self.size.unwrap_or(SIZE_CHOSEN_BY_CLIENT);
        let (width, height) = (to_protocol_int(size.width)?, to_protocol_int(size.height)?);
        let stride = width
            .checked_mul(XRGB8888_PIXEL_BYTES)
            .ok_or_else(|| too_large(size.width))?;
        let pixels = self.state.pixels(size);
        let file = shm::create_memory_file(c"ftlproxy-desktop-frame", &pixels)?;
        let pool = self
            .shm
            .create_pool(file.as_fd(), to_protocol_int(pixels.len())?, qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Xrgb8888, qh, ());
        destroy_pool_whose_buffer_keeps_its_memory(&pool);
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, width, height);
        let shown = self.size.map(|size| Event::Presented {
            size,
            state: self.state.clone(),
        });
        let _callback = self.surface.frame(qh, shown);
        self.surface.commit();
        Ok(())
    }

    fn report(&mut self, event: &Event) {
        if let Err(error) = write_event(event) {
            self.failed = Some(ClientError::Report(error));
        }
    }
}

fn write_event(event: &Event) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, event)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn to_protocol_int<T: TryInto<i32> + fmt::Display + Copy>(value: T) -> io::Result<i32> {
    value.try_into().map_err(|_| too_large(value))
}

fn too_large(value: impl fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{value} is too large for a buffer"),
    )
}

fn size_from_configure(width: i32, height: i32) -> Option<Size> {
    let positive = |value: i32| u32::try_from(value).ok().filter(|value| *value > 0);
    Some(Size {
        width: positive(width)?,
        height: positive(height)?,
    })
}

delegate_dispatch!(Window: [wl_registry::WlRegistry: GlobalListContents] => Registry);
delegate_noop!(Window: wl_compositor::WlCompositor);
delegate_noop!(Window: wl_shm_pool::WlShmPool);
delegate_noop!(Window: ignore wl_shm::WlShm);
delegate_noop!(Window: ignore wl_surface::WlSurface);

impl Dispatch<wl_buffer::WlBuffer, ()> for Window {
    fn event(
        _: &mut Window,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Window>,
    ) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Option<Event>> for Window {
    fn event(
        window: &mut Window,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        shown: &Option<Event>,
        _: &Connection,
        _: &QueueHandle<Window>,
    ) {
        if let (wl_callback::Event::Done { .. }, Some(shown)) = (event, shown) {
            window.report(shown);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(
        _: &mut Window,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Window>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(
        window: &mut Window,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Window>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            window.draw(qh);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(
        window: &mut Window,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Window>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                window.size = size_from_configure(width, height);
            }
            xdg_toplevel::Event::Close => window.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Window {
    fn event(
        window: &mut Window,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Window>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        if capabilities.contains(wl_seat::Capability::Keyboard) && window.keyboard.is_none() {
            window.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if capabilities.contains(wl_seat::Capability::Pointer) && window.pointer.is_none() {
            window.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Window {
    fn event(
        window: &mut Window,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Window>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => window.report(&Event::Focused),
            wl_keyboard::Event::Key {
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                window.state.press_key();
                window.draw(qh);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Window {
    fn event(
        window: &mut Window,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Window>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                hide_cursor(pointer, serial);
                window.pointer_at = Some(Position {
                    x: surface_x,
                    y: surface_y,
                });
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                window.pointer_at = Some(Position {
                    x: surface_x,
                    y: surface_y,
                });
            }
            wl_pointer::Event::Leave { .. } => window.pointer_at = None,
            wl_pointer::Event::Button {
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                if let Some(at) = window.pointer_at {
                    window.state.click(at);
                    window.draw(qh);
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug)]
pub(crate) enum ClientError {
    Wayland(ConnectionError),
    Draw(io::Error),
    Report(io::Error),
}

impl From<ConnectionError> for ClientError {
    fn from(error: ConnectionError) -> Self {
        ClientError::Wayland(error)
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Wayland(error) => error.fmt(f),
            ClientError::Draw(error) => write!(f, "draw a frame: {error}"),
            ClientError::Report(error) => write!(f, "report an event: {error}"),
        }
    }
}

impl error::Error for ClientError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            ClientError::Wayland(error) => Some(error),
            ClientError::Draw(error) | ClientError::Report(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dimension_of_zero_leaves_the_size_to_the_client() {
        let size = Size {
            width: 1280,
            height: 720,
        };
        assert_eq!(size_from_configure(1280, 720), Some(size));
        assert_eq!(size_from_configure(0, 720), None);
        assert_eq!(size_from_configure(1280, -1), None);
    }

    #[test]
    fn a_closed_connection_ends_the_client() {
        let closed = |kind: io::ErrorKind| DispatchError::Backend(WaylandError::Io(kind.into()));
        assert!(ended_by_compositor(&closed(io::ErrorKind::BrokenPipe)));
        assert!(ended_by_compositor(&closed(io::ErrorKind::ConnectionReset)));
        assert!(!ended_by_compositor(&closed(io::ErrorKind::InvalidData)));
    }
}
