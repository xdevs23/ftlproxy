// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{AddrParseError, Shutdown, SocketAddr, TcpStream};
use std::num::ParseIntError;
use std::str::FromStr;

use ftlproxy_wire::{HEADER_LEN, OutOfMemory, RequestId, frame_len};
use vsock::VsockStream;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    Vsock { cid: u32, port: u32 },
    Tcp(SocketAddr),
}

impl FromStr for Address {
    type Err = ParseAddressError;

    fn from_str(text: &str) -> Result<Address, ParseAddressError> {
        let unrecognized = || ParseAddressError::Unrecognized(text.to_owned());
        match text.split_once(':') {
            Some(("vsock", rest)) => {
                let (cid, port) = rest.split_once(':').ok_or_else(unrecognized)?;
                Ok(Address::Vsock {
                    cid: cid.parse().map_err(ParseAddressError::Cid)?,
                    port: port.parse().map_err(ParseAddressError::Port)?,
                })
            }
            Some(("tcp", rest)) => rest
                .parse()
                .map(Address::Tcp)
                .map_err(ParseAddressError::Tcp),
            _ => Err(unrecognized()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseAddressError {
    Unrecognized(String),
    Cid(ParseIntError),
    Port(ParseIntError),
    Tcp(AddrParseError),
}

impl fmt::Display for ParseAddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseAddressError::Unrecognized(text) => {
                write!(
                    f,
                    "{text:?} is neither vsock:<cid>:<port> nor tcp:<ip>:<port>"
                )
            }
            ParseAddressError::Cid(error) => {
                write!(f, "the context id of a vsock address: {error}")
            }
            ParseAddressError::Port(error) => write!(f, "the port of a vsock address: {error}"),
            ParseAddressError::Tcp(error) => write!(f, "a TCP address: {error}"),
        }
    }
}

impl Error for ParseAddressError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ParseAddressError::Unrecognized(_) => None,
            ParseAddressError::Cid(error) | ParseAddressError::Port(error) => Some(error),
            ParseAddressError::Tcp(error) => Some(error),
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Address::Vsock { cid, port } => write!(f, "vsock:{cid}:{port}"),
            Address::Tcp(address) => write!(f, "tcp:{address}"),
        }
    }
}

impl Address {
    pub(crate) fn connect(&self) -> io::Result<Link> {
        let stream: Stream = match self {
            Address::Vsock { cid, port } => {
                Box::new(VsockStream::connect_with_cid_port(*cid, *port)?)
            }
            Address::Tcp(address) => {
                let stream = TcpStream::connect(address)?;
                stream.set_nodelay(true)?;
                Box::new(stream)
            }
        };
        Ok(Link::new(stream))
    }
}

pub(crate) type Stream = Box<dyn ReadWrite>;

pub(crate) trait ReadWrite: Read + Write + Send {
    fn try_clone(&self) -> io::Result<Stream>;

    fn shutdown(&self, how: Shutdown) -> io::Result<()>;
}

impl ReadWrite for TcpStream {
    fn try_clone(&self) -> io::Result<Stream> {
        Ok(Box::new(TcpStream::try_clone(self)?))
    }

    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        TcpStream::shutdown(self, how)
    }
}

impl ReadWrite for VsockStream {
    fn try_clone(&self) -> io::Result<Stream> {
        Ok(Box::new(VsockStream::try_clone(self)?))
    }

    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        VsockStream::shutdown(self, how)
    }
}

pub(crate) struct Link {
    stream: Stream,
    next: u64,
}

impl Link {
    pub(crate) fn new(stream: Stream) -> Link {
        Link { stream, next: 1 }
    }

    pub(crate) fn try_clone(&self) -> io::Result<Link> {
        Ok(Link::new(self.stream.try_clone()?))
    }

    pub(crate) fn shutdown(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Both)
    }

    pub(crate) fn finish_sending(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Write)
    }

    pub(crate) fn request(
        &mut self,
        encode: impl FnOnce(RequestId, &mut Vec<u8>) -> Result<(), OutOfMemory>,
    ) -> io::Result<(RequestId, Vec<u8>)> {
        let id = self.send_request(encode)?;
        let reply = self
            .receive()?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        Ok((id, reply))
    }

    pub(crate) fn send_request(
        &mut self,
        encode: impl FnOnce(RequestId, &mut Vec<u8>) -> Result<(), OutOfMemory>,
    ) -> io::Result<RequestId> {
        let id = RequestId(self.next);
        self.next += 1;
        self.send(|frame| encode(id, frame))?;
        Ok(id)
    }

    pub(crate) fn send(
        &mut self,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), OutOfMemory>,
    ) -> io::Result<()> {
        let mut frame = Vec::new();
        encode(&mut frame).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        self.stream.write_all(&frame)
    }

    pub(crate) fn receive(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut frame = vec![0; HEADER_LEN];
        match self.stream.read_exact(&mut frame) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            other => other?,
        }
        let len = frame_len(&frame).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let payload = (len - HEADER_LEN) as u64;
        if (&mut self.stream).take(payload).read_to_end(&mut frame)? as u64 != payload {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Some(frame))
    }
}

pub(crate) fn unanswered() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the reply does not answer the request",
    )
}
