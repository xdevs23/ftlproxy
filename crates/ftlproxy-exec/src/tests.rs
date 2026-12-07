// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_exec_transport::Transport;

use crate::{Source, SourceKind};

#[test]
fn sources_read_as_they_print() {
    for text in [
        "vsock:2:22598",
        "tcp:127.0.0.1:5000",
        "tcp:[::1]:5000",
        "tcp:gpu-box:5000",
        "unix:/run/ftlproxy/hostd.sock",
        "snapshot:tests/a.json",
        "node:/dev/dri/renderD128",
    ] {
        let source: Source = text.parse().unwrap();
        assert_eq!(source.to_string(), text);
    }
    assert_eq!("snapshot:a".parse(), Ok(Source::Snapshot("a".into())));
    for text in [
        "vsock:2",
        "vsock:x:1",
        "tcp:5000",
        "tcp::5000",
        "tcp:::1:5000",
        "tcp:host:70000",
        "unix:",
        "file:a",
    ] {
        assert!(text.parse::<Source>().is_err(), "{text}");
    }
}

#[test]
fn each_remote_address_has_its_own_kind() {
    let kind = |text: &str| source(text).kind();
    assert_eq!(kind("vsock:2:22598"), SourceKind::Remote(Transport::Vsock));
    assert_eq!(kind("tcp:[::1]:5000"), SourceKind::Remote(Transport::Tcp));
    assert_eq!(kind("tcp:gpu-box:5000"), SourceKind::Remote(Transport::Tcp));
    assert_eq!(
        kind("unix:/run/hostd.sock"),
        SourceKind::Remote(Transport::Unix)
    );
    assert_eq!(kind("node:/dev/dri/renderD128"), SourceKind::Node);
    assert_eq!(kind("snapshot:a.json"), SourceKind::Snapshot);
    assert!(source("unix:/run/hostd.sock").is_remote());
}

#[test]
fn only_the_snapshot_file_of_a_source_is_mapped() {
    let copy = |_: &std::path::Path| Ok::<_, ()>(std::path::PathBuf::from("copy.json"));
    let mapped = |text: &str| source(text).map_file(copy).unwrap().to_string();
    assert_eq!(mapped("snapshot:a.json"), "snapshot:copy.json");
    assert_eq!(
        mapped("node:/dev/dri/renderD128"),
        "node:/dev/dri/renderD128"
    );
    assert_eq!(mapped("vsock:2:22598"), "vsock:2:22598");
    assert_eq!(
        source("snapshot:a.json").file(),
        Some(std::path::Path::new("a.json"))
    );
    assert_eq!(source("node:/dev/dri/renderD128").file(), None);
    assert!(source("vsock:2:22598").is_remote());
    assert!(!source("node:/dev/dri/renderD128").is_remote());
    assert!(!source("snapshot:a.json").is_emulated());
    #[cfg(feature = "emulated")]
    {
        assert_eq!(mapped("emulated:a.json"), "emulated:copy.json");
        assert!(source("emulated:a.json").is_emulated());
    }
}

fn source(text: &str) -> Source {
    text.parse().unwrap()
}
