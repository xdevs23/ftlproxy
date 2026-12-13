// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::path::Path;

use ftlproxy_display_uapi::DisplayToken;
use ftlproxy_wire::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendFlags, SocketAddrUnix, SocketFlags, SocketType, connect, recvmsg,
    sendmsg, socket_with,
};

use crate::protocol::{Op, REPLY_LEN, Reply, Request};

#[derive(Debug)]
pub enum ClientError {
    InvalidPath(io::Error),
    Connect(io::Error),
    Send(io::Error),
    Receive(io::Error),
    Disconnected,
    Protocol(&'static str),
    Remote(Errno),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::InvalidPath(_) => f.write_str("invalid Unix socket path"),
            ClientError::Connect(_) => f.write_str("cannot connect to display redeem socket"),
            ClientError::Send(_) => f.write_str("cannot send display redeem request"),
            ClientError::Receive(_) => f.write_str("cannot receive display redeem reply"),
            ClientError::Disconnected => f.write_str("display redeem server closed the connection"),
            ClientError::Protocol(detail) => write!(f, "display redeem protocol error: {detail}"),
            ClientError::Remote(errno) => {
                write!(f, "display redeem rejected with errno {}", errno.get())
            }
        }
    }
}

impl Error for ClientError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ClientError::InvalidPath(source)
            | ClientError::Connect(source)
            | ClientError::Send(source)
            | ClientError::Receive(source) => Some(source),
            ClientError::Disconnected | ClientError::Protocol(_) | ClientError::Remote(_) => None,
        }
    }
}

pub struct RedeemClient {
    socket: OwnedFd,
}

impl RedeemClient {
    /// Connects to a display redeem `AF_UNIX` `SOCK_SEQPACKET` socket at `path`.
    ///
    /// # Errors
    ///
    /// Fails if `path` is not a valid Unix socket address or connecting fails.
    pub fn connect(path: &Path) -> Result<RedeemClient, ClientError> {
        let addr = SocketAddrUnix::new(path).map_err(|e| ClientError::InvalidPath(e.into()))?;
        let socket = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| ClientError::Connect(e.into()))?;
        connect(&socket, &addr).map_err(|e| ClientError::Connect(e.into()))?;
        Ok(RedeemClient { socket })
    }

    /// Wraps an already-connected `AF_UNIX` `SOCK_SEQPACKET` socket.
    #[must_use]
    pub fn from_fd(socket: OwnedFd) -> RedeemClient {
        RedeemClient { socket }
    }

    /// Redeems an exported host `dma-buf` token for its file descriptor and byte size.
    ///
    /// Requires `&mut self` to serialize request/reply exchanges on the `SOCK_SEQPACKET` stream.
    ///
    /// # Errors
    ///
    /// Fails on transport, protocol, or remote errors.
    pub fn redeem_dmabuf(&mut self, token: DisplayToken) -> Result<(OwnedFd, u64), ClientError> {
        self.exchange(Op::RedeemDmabuf, token)
    }

    /// Redeems an exported host `drm_syncobj` token for its file descriptor.
    ///
    /// Requires `&mut self` to serialize request/reply exchanges on the `SOCK_SEQPACKET` stream.
    ///
    /// # Errors
    ///
    /// Fails on transport, protocol, or remote errors.
    pub fn redeem_syncobj(&mut self, token: DisplayToken) -> Result<OwnedFd, ClientError> {
        let (fd, size) = self.exchange(Op::RedeemSyncobj, token)?;
        if size != 0 {
            return Err(ClientError::Protocol("syncobj reply carried non-zero size"));
        }
        Ok(fd)
    }

    fn exchange(&mut self, op: Op, token: DisplayToken) -> Result<(OwnedFd, u64), ClientError> {
        let request = Request { op, token }.encode();
        let iov = [IoSlice::new(&request)];
        let mut control = SendAncillaryBuffer::default();
        loop {
            match sendmsg(&self.socket, &iov, &mut control, SendFlags::NOSIGNAL) {
                Ok(sent) if sent == request.len() => break,
                Ok(_) => return Err(ClientError::Protocol("short write on seqpacket socket")),
                Err(rustix::io::Errno::INTR) => {}
                Err(err) => return Err(ClientError::Send(err.into())),
            }
        }

        let mut buf = [0u8; REPLY_LEN];
        let mut recv_iov = [IoSliceMut::new(&mut buf)];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut recv_control = RecvAncillaryBuffer::new(&mut space);
        let received = loop {
            match recvmsg(
                &self.socket,
                &mut recv_iov,
                &mut recv_control,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Ok(received) => break received,
                Err(rustix::io::Errno::INTR) => {}
                Err(err) => return Err(ClientError::Receive(err.into())),
            }
        };

        if received.bytes == 0 {
            return Err(ClientError::Disconnected);
        }
        if received.flags.contains(ReturnFlags::TRUNC)
            || received.flags.contains(ReturnFlags::CTRUNC)
            || received.bytes != REPLY_LEN
        {
            return Err(ClientError::Protocol("truncated or wrong-sized reply"));
        }

        let reply = Reply::decode(&buf).ok_or(ClientError::Protocol("malformed reply header"))?;
        let mut fds = Vec::new();
        for msg in recv_control.drain() {
            if let RecvAncillaryMessage::ScmRights(rights) = msg {
                fds.extend(rights);
            }
        }

        if reply.status != 0 {
            if !fds.is_empty() {
                return Err(ClientError::Protocol(
                    "error reply carried file descriptors",
                ));
            }
            let errno = Errno::new(reply.status)
                .ok_or(ClientError::Protocol("invalid errno in error reply"))?;
            return Err(ClientError::Remote(errno));
        }

        let mut fds = fds.into_iter();
        let fd = fds.next().ok_or(ClientError::Protocol(
            "success reply missing file descriptor",
        ))?;
        if fds.next().is_some() {
            return Err(ClientError::Protocol(
                "success reply carried multiple file descriptors",
            ));
        }
        Ok((fd, reply.size))
    }
}
