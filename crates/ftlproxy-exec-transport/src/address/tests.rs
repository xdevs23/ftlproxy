// SPDX-License-Identifier: GPL-3.0-only

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::{Address, ParseAddressError, TcpAddress, Transport};

fn parsed(text: &str) -> Result<Address, ParseAddressError> {
    text.parse()
}

#[test]
fn addresses_read_as_they_print() {
    for text in [
        "vsock:2:22598",
        "tcp:127.0.0.1:9900",
        "tcp:[::1]:9900",
        "tcp:[fe80::1%2]:9900",
        "tcp:gpu-box:9900",
        "tcp:gpu-box.lan:9900",
        "unix:/run/ftlproxy/hostd.sock",
        "unix:relative.sock",
    ] {
        assert_eq!(parsed(text).unwrap().to_string(), text);
    }
}

#[test]
fn each_form_of_tcp_address_reads_into_its_variant() {
    assert_eq!(
        parsed("tcp:127.0.0.1:9900"),
        Ok(Address::from(SocketAddr::from((Ipv4Addr::LOCALHOST, 9900))))
    );
    assert_eq!(
        parsed("tcp:[::1]:9900"),
        Ok(Address::Tcp(TcpAddress::Socket(SocketAddr::from((
            Ipv6Addr::LOCALHOST,
            9900
        )))))
    );
    assert_eq!(
        parsed("tcp:localhost:9900"),
        Ok(Address::Tcp(TcpAddress::Host {
            host: "localhost".into(),
            port: 9900
        }))
    );
    assert_eq!(
        parsed("unix:/run/hostd.sock"),
        Ok(Address::Unix("/run/hostd.sock".into()))
    );
}

#[test]
fn malformed_addresses_name_what_is_wrong() {
    assert_eq!(parsed("tcp::9900"), Err(ParseAddressError::EmptyHost));
    assert_eq!(
        parsed("tcp:::1:9900"),
        Err(ParseAddressError::InvalidHost("::1".into()))
    );
    assert_eq!(
        parsed("tcp:[::1:9900"),
        Err(ParseAddressError::InvalidHost("[::1".into()))
    );
    assert!(matches!(
        parsed("tcp:gpu-box:99999"),
        Err(ParseAddressError::TcpPort(_))
    ));
    assert!(matches!(
        parsed("tcp:gpu-box:"),
        Err(ParseAddressError::TcpPort(_))
    ));
    assert!(matches!(
        parsed("tcp:[::1]:70000"),
        Err(ParseAddressError::TcpPort(_))
    ));
    assert_eq!(
        parsed("tcp:9900"),
        Err(ParseAddressError::Unrecognized("tcp:9900".into()))
    );
    assert_eq!(parsed("unix:"), Err(ParseAddressError::EmptyPath));
    assert!(matches!(
        parsed("vsock:x:1"),
        Err(ParseAddressError::Cid(_))
    ));
    assert!(matches!(
        parsed("vsock:2:x"),
        Err(ParseAddressError::VsockPort(_))
    ));
    assert_eq!(
        parsed("file:a"),
        Err(ParseAddressError::Unrecognized("file:a".into()))
    );
}

#[test]
fn each_address_names_its_transport() {
    let transport = |text: &str| parsed(text).unwrap().transport();
    assert_eq!(transport("vsock:2:22598"), Transport::Vsock);
    assert_eq!(transport("tcp:127.0.0.1:9900"), Transport::Tcp);
    assert_eq!(transport("tcp:gpu-box:9900"), Transport::Tcp);
    assert_eq!(transport("unix:/run/hostd.sock"), Transport::Unix);
}
