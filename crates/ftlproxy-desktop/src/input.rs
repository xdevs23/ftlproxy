// SPDX-License-Identifier: GPL-3.0-only

use std::os::fd::AsFd;
use std::path::Path;
use std::{error, fmt, io};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{EventQueue, delegate_dispatch, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

use crate::scene::{Action, Pixel, Size};
use crate::shm;
use crate::wayland::{self, ConnectionError, Registry};

const KEY_ENTER: u32 = 28;

const KEYMAP: &[u8] = b"xkb_keymap {
  xkb_keycodes \"ftlproxy\" { minimum = 8; maximum = 255; <RTRN> = 36; };
  xkb_types \"ftlproxy\" { };
  xkb_compatibility \"ftlproxy\" { };
  xkb_symbols \"ftlproxy\" { key <RTRN> { [ Return ] }; };
};
\0";

const BTN_LEFT: u32 = 0x110;

const UNUSED_TIME: u32 = 0;

pub(crate) struct Input {
    queue: EventQueue<Devices>,
    keyboard: zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    pointer: zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
}

impl Input {
    pub(crate) fn connect(socket: &Path) -> Result<Input, InputError> {
        let connection = wayland::connect(socket)?;
        let (globals, queue) =
            registry_queue_init::<Devices>(&connection).map_err(ConnectionError::Globals)?;
        let qh = queue.handle();
        let bind = ConnectionError::Bind;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(bind)?;
        let keyboards: zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(bind)?;
        let pointers: zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(bind)?;
        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let keymap = shm::create_memory_file(c"ftlproxy-desktop-keymap", KEYMAP)
            .map_err(InputError::Keymap)?;
        let size = u32::try_from(KEYMAP.len()).expect("the keymap has a few hundred bytes");
        keyboard.keymap(
            wl_keyboard::KeymapFormat::XkbV1.into(),
            keymap.as_fd(),
            size,
        );
        let mut input = Input {
            queue,
            keyboard,
            pointer: pointers.create_virtual_pointer(Some(&seat), &qh, ()),
        };
        input.roundtrip()?;
        Ok(input)
    }

    pub(crate) fn send(&mut self, action: Action, output: Size) -> Result<(), InputError> {
        match action {
            Action::Key => self.press_key(),
            Action::Click { at } => self.click(at, output),
        }
    }

    fn press_key(&mut self) -> Result<(), InputError> {
        for state in [
            wl_keyboard::KeyState::Pressed,
            wl_keyboard::KeyState::Released,
        ] {
            self.keyboard.key(UNUSED_TIME, KEY_ENTER, state.into());
        }
        self.roundtrip()
    }

    fn click(&mut self, at: Pixel, output: Size) -> Result<(), InputError> {
        self.pointer
            .motion_absolute(UNUSED_TIME, at.x, at.y, output.width, output.height);
        self.pointer.frame();
        for state in [
            wl_pointer::ButtonState::Pressed,
            wl_pointer::ButtonState::Released,
        ] {
            self.pointer.button(UNUSED_TIME, BTN_LEFT, state);
            self.pointer.frame();
        }
        self.roundtrip()
    }

    fn roundtrip(&mut self) -> Result<(), InputError> {
        let _dispatched =
            (self.queue.roundtrip(&mut Devices)).map_err(ConnectionError::Dispatch)?;
        Ok(())
    }
}

struct Devices;

delegate_dispatch!(Devices: [wl_registry::WlRegistry: GlobalListContents] => Registry);
delegate_noop!(Devices: ignore wl_seat::WlSeat);
delegate_noop!(Devices: zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1);
delegate_noop!(Devices: zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1);
delegate_noop!(Devices: zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1);
delegate_noop!(Devices: zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1);

#[derive(Debug)]
pub(crate) enum InputError {
    Wayland(ConnectionError),
    Keymap(io::Error),
}

impl From<ConnectionError> for InputError {
    fn from(error: ConnectionError) -> Self {
        InputError::Wayland(error)
    }
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputError::Wayland(error) => error.fmt(f),
            InputError::Keymap(error) => write!(f, "write the keymap: {error}"),
        }
    }
}

impl error::Error for InputError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            InputError::Wayland(error) => Some(error),
            InputError::Keymap(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XKB_KEYCODE_OFFSET: u32 = 8;

    #[test]
    fn the_keymap_numbers_the_key_by_its_evdev_code_plus_the_xkb_offset() {
        let keymap = std::str::from_utf8(KEYMAP).unwrap();
        let keycode = KEY_ENTER + XKB_KEYCODE_OFFSET;
        assert!(keymap.contains(&format!("minimum = {XKB_KEYCODE_OFFSET};")));
        assert!(keymap.contains(&format!("<RTRN> = {keycode};")));
    }

    #[test]
    fn the_keymap_is_a_string_that_ends_with_nul() {
        assert_eq!(KEYMAP.last(), Some(&0));
    }
}
