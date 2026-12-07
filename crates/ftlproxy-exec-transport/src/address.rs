// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::net::SocketAddr;
use std::num::ParseIntError;
use std::path::PathBuf;
use std::str::FromStr;

const VSOCK_SCHEME: &str = "vsock";
const TCP_SCHEME: &str = "tcp";
const UNIX_SCHEME: &str = "unix";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Vsock,
    Tcp,
    Unix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Vsock { cid: u32, port: u32 },
    Tcp(TcpAddress),
    Unix(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TcpAddress {
    Socket(SocketAddr),
    Host { host: String, port: u16 },
}

impl Transport {
    fn from_scheme(scheme: &str) -> Option<Transport> {
        match scheme {
            VSOCK_SCHEME => Some(Transport::Vsock),
            TCP_SCHEME => Some(Transport::Tcp),
            UNIX_SCHEME => Some(Transport::Unix),
            _ => None,
        }
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Transport::Vsock => VSOCK_SCHEME,
            Transport::Tcp => TCP_SCHEME,
            Transport::Unix => UNIX_SCHEME,
        })
    }
}

impl Address {
    #[must_use]
    pub fn transport(&self) -> Transport {
        match self {
            Address::Vsock { .. } => Transport::Vsock,
            Address::Tcp(_) => Transport::Tcp,
            Address::Unix(_) => Transport::Unix,
        }
    }
}

impl From<SocketAddr> for TcpAddress {
    fn from(address: SocketAddr) -> TcpAddress {
        TcpAddress::Socket(address)
    }
}

impl From<SocketAddr> for Address {
    fn from(address: SocketAddr) -> Address {
        Address::Tcp(address.into())
    }
}

impl FromStr for Address {
    type Err = ParseAddressError;

    fn from_str(text: &str) -> Result<Address, ParseAddressError> {
        let (transport, rest) = text
            .split_once(':')
            .and_then(|(scheme, rest)| Some((Transport::from_scheme(scheme)?, rest)))
            .ok_or_else(|| ParseAddressError::Unrecognized(text.to_owned()))?;
        match transport {
            Transport::Vsock => {
                let (cid, port) = rest
                    .split_once(':')
                    .ok_or_else(|| ParseAddressError::Unrecognized(text.to_owned()))?;
                Ok(Address::Vsock {
                    cid: cid.parse().map_err(ParseAddressError::Cid)?,
                    port: port.parse().map_err(ParseAddressError::VsockPort)?,
                })
            }
            Transport::Tcp => parse_tcp(text, rest).map(Address::Tcp),
            Transport::Unix if rest.is_empty() => Err(ParseAddressError::EmptyPath),
            Transport::Unix => Ok(Address::Unix(rest.into())),
        }
    }
}

fn parse_tcp(text: &str, rest: &str) -> Result<TcpAddress, ParseAddressError> {
    if let Ok(socket) = rest.parse() {
        return Ok(TcpAddress::Socket(socket));
    }
    let (host, port) = rest
        .rsplit_once(':')
        .ok_or_else(|| ParseAddressError::Unrecognized(text.to_owned()))?;
    if host.is_empty() {
        return Err(ParseAddressError::EmptyHost);
    }
    let port = port.parse().map_err(ParseAddressError::TcpPort)?;
    if host.contains(|c: char| c == ':' || c == '[' || c == ']' || c.is_whitespace()) {
        return Err(ParseAddressError::InvalidHost(host.to_owned()));
    }
    Ok(TcpAddress::Host {
        host: host.to_owned(),
        port,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseAddressError {
    Unrecognized(String),
    Cid(ParseIntError),
    VsockPort(ParseIntError),
    EmptyHost,
    InvalidHost(String),
    TcpPort(ParseIntError),
    EmptyPath,
}

impl fmt::Display for ParseAddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseAddressError::Unrecognized(text) => write!(
                f,
                "{text:?} is none of {VSOCK_SCHEME}:<cid>:<port>, {TCP_SCHEME}:<ip>:<port>, \
                 {TCP_SCHEME}:[<ipv6>]:<port>, {TCP_SCHEME}:<host>:<port> and {UNIX_SCHEME}:<path>"
            ),
            ParseAddressError::Cid(_) => f.write_str("the context id of a vsock address"),
            ParseAddressError::VsockPort(_) => f.write_str("the port of a vsock address"),
            ParseAddressError::EmptyHost => f.write_str("a TCP address without a host"),
            ParseAddressError::InvalidHost(host) => write!(
                f,
                "{host:?} is neither an IP address nor a host name, as an IPv6 address needs \
                 brackets"
            ),
            ParseAddressError::TcpPort(_) => f.write_str("the port of a TCP address"),
            ParseAddressError::EmptyPath => f.write_str("a Unix socket address without a path"),
        }
    }
}

impl Error for ParseAddressError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ParseAddressError::Cid(error)
            | ParseAddressError::VsockPort(error)
            | ParseAddressError::TcpPort(error) => Some(error),
            ParseAddressError::Unrecognized(_)
            | ParseAddressError::EmptyHost
            | ParseAddressError::InvalidHost(_)
            | ParseAddressError::EmptyPath => None,
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Address::Vsock { cid, port } => write!(f, "{}:{cid}:{port}", Transport::Vsock),
            Address::Tcp(address) => write!(f, "{}:{address}", Transport::Tcp),
            Address::Unix(path) => write!(f, "{}:{}", Transport::Unix, path.display()),
        }
    }
}

impl fmt::Display for TcpAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TcpAddress::Socket(address) => address.fmt(f),
            TcpAddress::Host { host, port } => write!(f, "{host}:{port}"),
        }
    }
}

#[cfg(test)]
mod tests;
