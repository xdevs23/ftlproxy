// SPDX-License-Identifier: GPL-3.0-only

// QEMU 11.1.2 qemu_config_foreach in util/qemu-config.c; checked on 2026-11-24.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use crate::options::{CONFIG_LINE_LIMIT, OptionGroup, QemuOption, config_file};
use crate::{SocketPath, SocketPathError, TransportDevice, UnfitConfigValue};

fn device(socket: &str) -> TransportDevice {
    TransportDevice {
        socket: SocketPath::new(PathBuf::from(socket)).unwrap(),
    }
}

#[test]
fn a_section_opens_with_the_name_and_id_and_quotes_each_value_as_given() {
    let group = OptionGroup {
        name: "netdev",
        id: Some("uplink"),
        options: vec![
            QemuOption::new("type", "user"),
            QemuOption::new("smb", "/srv/share,a"),
        ],
    };

    assert_eq!(
        group.config_section().unwrap(),
        "[netdev \"uplink\"]\n  type = \"user\"\n  smb = \"/srv/share,a\"\n"
    );
}

#[test]
fn a_section_without_an_id_opens_with_the_name_alone() {
    let group = OptionGroup {
        name: "drive",
        id: None,
        options: vec![QemuOption::new("if", "virtio")],
    };

    assert_eq!(
        group.config_section().unwrap(),
        "[drive]\n  if = \"virtio\"\n"
    );
}

#[test]
fn a_config_file_is_the_sections_of_its_groups_with_a_blank_line_between_them() {
    let group = |name, id, key| OptionGroup {
        name,
        id: Some(id),
        options: vec![QemuOption::new(key, "on")],
    };

    assert_eq!(
        config_file(&[
            group("netdev", "uplink", "ipv6"),
            group("device", "nic", "rombar")
        ])
        .unwrap(),
        "[netdev \"uplink\"]\n  ipv6 = \"on\"\n\n[device \"nic\"]\n  rombar = \"on\"\n"
    );
}

#[test]
fn a_config_file_refuses_a_value_that_is_not_utf8() {
    let group = OptionGroup {
        name: "netdev",
        id: Some("uplink"),
        options: vec![QemuOption::new("smb", OsStr::from_bytes(b"/srv/\xff"))],
    };

    assert_eq!(config_file(&[group]), Err(UnfitConfigValue::NotUnicode));
}

#[test]
fn the_device_refers_to_the_character_device_by_its_id() {
    let [chardev, transport] = device("/run/ftlproxy/vm.sock").option_groups();
    let id = chardev.id.unwrap();

    assert!(transport.options.contains(&QemuOption::new("chardev", id)));
}

#[test]
fn the_character_device_connects_to_the_socket_of_the_device() {
    let device = device("/run/ftlproxy/vm.sock");
    let [chardev, _] = device.option_groups();

    assert!(chardev.options.contains(&device.socket.option()));
}

#[test]
fn a_socket_path_refuses_a_quote() {
    let refused = SocketPath::new(PathBuf::from("/run/ftlproxy/\"vm\".sock"));

    assert!(matches!(
        refused,
        Err(SocketPathError::Unfit {
            unfit: UnfitConfigValue::Quote,
            ..
        })
    ));
}

#[test]
fn a_socket_path_refuses_a_line_break_and_a_carriage_return() {
    for path in [
        "/run/ftlproxy/vm\n[device]\n.sock",
        "/run/ftlproxy/vm\r.sock",
    ] {
        let refused = SocketPath::new(PathBuf::from(path));

        assert!(
            matches!(
                refused,
                Err(SocketPathError::Unfit {
                    unfit: UnfitConfigValue::ControlCharacter,
                    ..
                })
            ),
            "{path:?}"
        );
    }
}

#[test]
fn a_socket_path_refuses_a_path_that_is_not_utf8() {
    let refused = SocketPath::new(PathBuf::from(OsStr::from_bytes(b"/run/\xff.sock")));

    assert!(matches!(
        refused,
        Err(SocketPathError::Unfit {
            unfit: UnfitConfigValue::NotUnicode,
            ..
        })
    ));
}

#[test]
fn a_socket_path_refuses_an_empty_path() {
    assert!(matches!(
        SocketPath::new(PathBuf::new()),
        Err(SocketPathError::Empty)
    ));
}

#[test]
fn an_option_takes_the_longest_line_that_qemu_reads_and_no_longer() {
    let line_around_value = "  path = \"\"\n".len();
    let longest = "/".repeat(CONFIG_LINE_LIMIT - line_around_value);

    assert!(QemuOption::new("path", &longest).config_line().is_ok());
    assert_eq!(
        QemuOption::new("path", longest + "/").config_line(),
        Err(UnfitConfigValue::TooLong { line_length: 1024 })
    );
}

#[test]
fn the_longest_socket_path_binds_a_listener_and_one_more_byte_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let socket_path = |length: usize| directory.path().join("s".repeat(length));
    let longest = (1..CONFIG_LINE_LIMIT)
        .take_while(|&length| SocketPath::new(socket_path(length)).is_ok())
        .last()
        .unwrap();

    assert!(UnixListener::bind(socket_path(longest)).is_ok());
    assert!(matches!(
        SocketPath::new(socket_path(longest + 1)),
        Err(SocketPathError::TooLongForSocketAddress { .. })
    ));
}
