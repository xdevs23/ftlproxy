// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;

use crate::drm::GemClose;

use super::*;

#[derive(Clone, Copy, Debug, Default)]
struct Vendor;

#[derive(Clone, Copy, Debug)]
struct Control;

const NODE: CharacterNode = CharacterNode {
    name: c"examplectl",
    major: 240,
    minor: Minor::Fixed(7),
    mode: 0o666,
    maps: Memory::System,
};

impl CharacterDevices for Vendor {
    type Registry = Control;

    const CHARACTER_DEVICES: &'static [CharacterDevice<Control>] = &[CharacterDevice {
        node: NODE,
        registry: Control,
    }];
}

impl Registry for Vendor {
    fn ioctl<V: Visitor>(&self, _: u32) -> Option<Ioctl<V>> {
        None
    }
}

impl Registry for Control {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        (nr == ftlproxy_uapi::ioc_nr(DRM_IOCTL_GEM_CLOSE))
            .then(Ioctl::new::<GemClose, DRM_IOCTL_GEM_CLOSE>)
    }
}

impl Driver for Control {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &[]
    }

    fn forwards(&self, nr: u32) -> bool {
        nr == GEM_CLOSE
    }

    fn local(&self, _: u32, _: &mut [u8], _: &mut dyn GuestServices) -> Option<Result<(), Errno>> {
        None
    }

    fn rewrite(&self, _: Operation) -> Option<&'static Rewrite> {
        None
    }

    fn create_memory_object(
        &self,
        _: u64,
        _: &mut DriverState,
        _: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        Err(Errno::EINVAL)
    }
}

const GEM_CLOSE: u32 = ftlproxy_uapi::ioc_nr(DRM_IOCTL_GEM_CLOSE);

#[test]
fn the_registry_of_a_file_is_that_of_the_render_node_or_of_its_character_device() {
    let render = VendorFile::render(Vendor);
    assert_eq!(render.file(), SessionFile::Render);
    assert!(render.ioctl::<Infallible>(GEM_CLOSE).is_none());

    let control = render.on(SessionFile::Character(0)).unwrap();
    assert_eq!(control.file(), SessionFile::Character(0));
    assert!(control.ioctl::<Infallible>(GEM_CLOSE).is_some());
    assert_eq!(
        control.on(SessionFile::Render).map(|file| file.file()),
        Some(SessionFile::Render)
    );
}

#[test]
fn a_vendor_has_no_file_beyond_its_character_devices() {
    assert!(
        VendorFile::render(Vendor)
            .on(SessionFile::Character(1))
            .is_none()
    );
}

#[test]
fn the_nodes_of_the_character_devices_name_their_files() {
    assert_eq!(VendorFile::<Vendor>::character_node(0), Some(NODE));
    assert_eq!(VendorFile::<Vendor>::character_node(1), None);
    assert!(VendorFile::render(Vendor).character_indices().eq([0]));
}

#[test]
fn a_command_calls_the_ioctl_that_has_it() {
    assert_eq!(called_ioctl(&Control, DRM_IOCTL_GEM_CLOSE), Some(GEM_CLOSE));
}

#[test]
fn a_command_that_differs_from_the_one_of_its_ioctl_calls_none() {
    let resized = ftlproxy_uapi::ioc_resized(DRM_IOCTL_GEM_CLOSE, 4).unwrap();
    let other_type = DRM_IOCTL_GEM_CLOSE ^ (1 << ftlproxy_uapi::drm::_IOC_TYPESHIFT);
    let other_direction = DRM_IOCTL_GEM_CLOSE | (2 << ftlproxy_uapi::drm::_IOC_DIRSHIFT);
    for cmd in [resized, other_type, other_direction] {
        assert_eq!(called_ioctl(&Control, cmd), None, "{cmd:#x}");
    }
}

#[test]
fn a_command_of_an_unregistered_number_calls_none() {
    assert_eq!(called_ioctl(&Vendor, DRM_IOCTL_GEM_CLOSE), None);
}
