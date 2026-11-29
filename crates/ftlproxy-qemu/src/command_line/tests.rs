// SPDX-License-Identifier: GPL-3.0-only

// QEMU 11.1.2 get_opt_value and opts_do_parse in util/qemu-option.c; checked on 2026-11-24.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use super::*;
use crate::QemuIdUnfit;

fn read_options(value: &OsStr) -> BTreeMap<String, Vec<u8>> {
    let mut options = vec![Vec::new()];
    let mut bytes = value.as_bytes().iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b',' if bytes.next_if_eq(&b',').is_none() => options.push(Vec::new()),
            byte => options.last_mut().unwrap().push(byte),
        }
    }
    let key_and_value = |option: Vec<u8>| {
        let equals = option.iter().position(|&byte| byte == b'=').unwrap();
        let key = String::from_utf8(option[..equals].to_vec()).unwrap();
        (key, option[equals + 1..].to_vec())
    };
    options.into_iter().map(key_and_value).collect()
}

fn options_of([_, value]: &[OsString; 2]) -> BTreeMap<String, Vec<u8>> {
    read_options(value)
}

fn id(id: &str) -> QemuId<'_> {
    QemuId::new(id).unwrap()
}

#[test]
fn a_share_gives_qemu_every_byte_of_its_path_and_its_tag_and_whether_it_is_read_only() {
    let path = OsStr::from_bytes(b"/srv/,a,,b\xff,");
    for (readonly, value) in [(true, "on"), (false, "off")] {
        let share = Virtfs {
            path: Path::new(path),
            tag: id("in"),
            readonly,
        };

        let options = options_of(&share.arguments());

        assert_eq!(options["path"], path.as_bytes());
        assert_eq!(options["mount_tag"], b"in");
        assert_eq!(options["readonly"], value.as_bytes());
    }
}

#[test]
fn a_drive_gives_qemu_every_byte_of_its_file_and_whether_it_is_read_only() {
    let file = OsStr::from_bytes(b"/store/a,b,,c\xfe.erofs");
    for (readonly, value) in [(true, "on"), (false, "off")] {
        let drive = Drive::new(Path::new(file), readonly).unwrap();

        let options = options_of(&drive.arguments());

        assert_eq!(options["file"], file.as_bytes());
        assert_eq!(options["readonly"], value.as_bytes());
    }
}

#[test]
fn a_drive_refuses_a_file_from_which_qemu_could_read_a_protocol() {
    for file in ["nbd:x", "", "a:b/img", "json:{}", "store/image.erofs"] {
        let refused = Drive::new(Path::new(file), true).err();

        assert_eq!(
            refused,
            Some(DriveFileUnfit { file: file.into() }),
            "{file:?}"
        );
    }
}

#[test]
fn an_id_takes_only_the_form_of_a_qemu_id() {
    for fit in ["in", "Out", "a-b.c_9"] {
        assert_eq!(QemuId::new(fit).map(QemuId::as_str), Ok(fit));
    }
    for unfit in ["a,b", "9a", "", "a b", "-a", "_a", "tag\u{e9}"] {
        assert_eq!(QemuId::new(unfit), Err(QemuIdUnfit), "{unfit:?}");
    }
}

#[test]
fn the_kernel_and_its_initramfs_reach_qemu_with_every_byte_of_their_paths() {
    let (image, initramfs) = (OsStr::from_bytes(b"/k,\xff"), OsStr::from_bytes(b"/i\xfe"));
    let kernel = DirectKernel {
        image: Path::new(image),
        initramfs: Path::new(initramfs),
        append: "console=ttyS0",
    };

    let arguments = kernel.arguments();

    assert!(arguments.contains(&image.to_owned()));
    assert!(arguments.contains(&initramfs.to_owned()));
}

#[test]
fn a_monitor_and_its_character_device_have_its_id_and_every_byte_of_its_socket_path() {
    let socket = OsStr::from_bytes(b"/run/a,b\xff.sock");
    let socket = Path::new(socket);
    let listening = Monitor {
        id: id("q"),
        socket,
    }
    .arguments();
    let connecting = ConnectingMonitor {
        id: id("w"),
        socket,
    }
    .arguments();
    for ([_, chardev, object_option, monitor], id) in [(&listening, "q"), (&connecting, "w")] {
        let (chardev, monitor) = (read_options(chardev), read_options(monitor));

        assert_eq!(chardev["path"], socket.as_os_str().as_bytes());
        assert_eq!(chardev["id"], id.as_bytes());
        assert_eq!(object_option, "-object");
        assert_eq!(monitor["qom-type"], b"monitor-qmp");
        assert_eq!(monitor["id"], id.as_bytes());
        assert_eq!(monitor["chardev"], id.as_bytes());
    }
    let [_, chardev, ..] = &listening;
    assert_eq!(read_options(chardev)["server"], b"on");
    let [_, chardev, ..] = &connecting;
    assert!(!read_options(chardev).contains_key("server"));
}

#[test]
fn the_machine_takes_shared_ram_from_a_memory_backend_and_other_ram_without_one() {
    let shared = Ram {
        mib: 2048,
        shared: true,
    }
    .arguments();
    let backend = shared.iter().position(|argument| argument == "-object");
    let machine = shared.iter().position(|argument| argument == "-machine");
    let (Some(backend), Some(machine)) = (backend, machine) else {
        panic!("{shared:?}");
    };

    assert_eq!(
        read_options(&shared[machine + 1])["memory-backend"],
        read_options(&shared[backend + 1])["id"]
    );
    let unshared = Ram {
        mib: 2048,
        shared: false,
    }
    .arguments();
    assert!(!unshared.iter().any(|argument| argument == "-object"));
}
