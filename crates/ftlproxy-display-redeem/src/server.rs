// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};

use ftlproxy_display_uapi::DisplayToken;
use ftlproxy_inherited_fd::{PeerCredentials, peer_credentials};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::Errno;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    RecvAncillaryBuffer, RecvFlags, ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage,
    SendFlags, SocketFlags, accept_with, recvmsg, sendmsg,
};
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::process::{Resource, getrlimit};

use crate::protocol::{DecodeError, Op, REQUEST_LEN, Reply, Request};

// Backoff interval when `accept` fails with `EMFILE`/`ENFILE` and there are no connected clients
// whose disconnect would otherwise wake the poll loop.
const FD_PRESSURE_RETRY: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 50_000_000,
};

pub trait Redeemer: Send + Sync {
    /// # Errors
    ///
    /// Fails with a Linux error number (for example `ENOENT` for an unknown token).
    fn redeem_dmabuf(
        &self,
        token: DisplayToken,
        peer: PeerCredentials,
    ) -> Result<(OwnedFd, u64), Errno>;

    /// # Errors
    ///
    /// Fails with a Linux error number (for example `ENOENT` for an unknown token).
    fn redeem_syncobj(&self, token: DisplayToken, peer: PeerCredentials) -> Result<OwnedFd, Errno>;
}

#[derive(Debug)]
pub enum ServerError {
    CreateShutdownPipe(io::Error),
    Poll(io::Error),
    Accept(io::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServerError::CreateShutdownPipe(_) => {
                f.write_str("cannot create display redeem shutdown pipe")
            }
            ServerError::Poll(_) => f.write_str("poll on display redeem server failed"),
            ServerError::Accept(_) => f.write_str("accept on display redeem listener failed"),
        }
    }
}

impl Error for ServerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ServerError::CreateShutdownPipe(source)
            | ServerError::Poll(source)
            | ServerError::Accept(source) => Some(source),
        }
    }
}

#[derive(Clone)]
pub struct Shutdown(Arc<Mutex<Option<OwnedFd>>>);

impl Shutdown {
    /// Closes the shutdown pipe write end, waking [`Server::serve_with`] permanently with
    /// `POLLHUP`.
    pub fn stop(&self) {
        drop(lock(&self.0).take());
    }

    #[must_use]
    pub fn is_stopped(&self) -> bool {
        lock(&self.0).is_none()
    }
}

pub struct Server {
    listener: OwnedFd,
    shutdown_rx: OwnedFd,
}

struct Client {
    fd: OwnedFd,
    peer: PeerCredentials,
}

enum ClientStep {
    Keep,
    Drop,
}

enum AcceptOutcome {
    Accepted(Client),
    Transient,
    FdExhausted,
}

impl Server {
    /// Creates a new display redeem server wrapping an already-listening `AF_UNIX` `SOCK_SEQPACKET`
    /// socket and returns a [`Shutdown`] handle that stops [`Server::serve_with`].
    ///
    /// Does not modify file status flags on `listener`.
    ///
    /// # Errors
    ///
    /// Fails if creating the internal shutdown pipe fails.
    pub fn new(listener: OwnedFd) -> Result<(Server, Shutdown), ServerError> {
        let (shutdown_rx, shutdown_tx) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)
            .map_err(|e| ServerError::CreateShutdownPipe(e.into()))?;
        Ok((
            Server {
                listener,
                shutdown_rx,
            },
            Shutdown(Arc::new(Mutex::new(Some(shutdown_tx)))),
        ))
    }

    /// Runs the poll loop, dispatching redemption requests to `redeemer` until [`Shutdown::stop`]
    /// is called or every [`Shutdown`] handle is dropped.
    ///
    /// # Errors
    ///
    /// Fails if `poll` or `accept` returns an unrecoverable OS error.
    pub fn serve_with(self, redeemer: &dyn Redeemer) -> Result<(), ServerError> {
        let client_limit = max_clients();
        let mut clients: Vec<Client> = Vec::new();
        let mut accept_paused = false;

        loop {
            let poll_listener = !accept_paused && clients.len() < client_limit;
            let timeout = (accept_paused && clients.is_empty()).then_some(&FD_PRESSURE_RETRY);

            let (stopped, timed_out, listener_ready, client_events) = {
                let mut pollfds = Vec::with_capacity(2 + clients.len());
                pollfds.push(PollFd::new(&self.shutdown_rx, PollFlags::IN));
                if poll_listener {
                    pollfds.push(PollFd::new(&self.listener, PollFlags::IN));
                }
                let client_start = pollfds.len();
                for client in &clients {
                    pollfds.push(PollFd::new(&client.fd, PollFlags::IN));
                }

                let ready = match poll(&mut pollfds, timeout) {
                    Ok(ready) => ready,
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(err) => return Err(ServerError::Poll(err.into())),
                };

                let stopped = !pollfds[0].revents().is_empty();
                let listener_ready = poll_listener && pollfds[1].revents().contains(PollFlags::IN);
                let client_events: Vec<PollFlags> = pollfds[client_start..]
                    .iter()
                    .map(PollFd::revents)
                    .collect();
                (stopped, ready == 0, listener_ready, client_events)
            };

            if stopped {
                break;
            }
            if timed_out {
                accept_paused = false;
            }

            for (index, revents) in client_events.into_iter().enumerate().rev() {
                if revents.is_empty() {
                    continue;
                }
                if matches!(handle_client(&clients[index], redeemer), ClientStep::Drop) {
                    drop(clients.swap_remove(index));
                    accept_paused = false;
                }
            }

            if listener_ready {
                match accept_one(&self.listener)? {
                    AcceptOutcome::Accepted(client) => clients.push(client),
                    AcceptOutcome::Transient => {}
                    AcceptOutcome::FdExhausted => accept_paused = true,
                }
            }
        }
        Ok(())
    }
}

fn max_clients() -> usize {
    // Derive simultaneous client headroom from RLIMIT_NOFILE when finite so the server leaves file
    // descriptors available for the listener, shutdown pipe, and redeemed dma-buf/syncobj fds.
    match getrlimit(Resource::Nofile).current {
        Some(soft) => usize::try_from(soft / 2).unwrap_or(usize::MAX).max(1),
        None => usize::MAX,
    }
}

fn accept_one(listener: &OwnedFd) -> Result<AcceptOutcome, ServerError> {
    match accept_with(listener, SocketFlags::NONBLOCK | SocketFlags::CLOEXEC) {
        Ok(fd) => {
            // `SO_PEERCRED` on a freshly accepted `AF_UNIX` socket only fails if the peer already
            // closed (`ENOTCONN`), which is equivalent to an immediate EOF.
            let Ok(peer) = peer_credentials(fd.as_fd()) else {
                return Ok(AcceptOutcome::Transient);
            };
            Ok(AcceptOutcome::Accepted(Client { fd, peer }))
        }
        Err(rustix::io::Errno::MFILE | rustix::io::Errno::NFILE) => Ok(AcceptOutcome::FdExhausted),
        Err(
            rustix::io::Errno::AGAIN
            | rustix::io::Errno::INTR
            | rustix::io::Errno::CONNABORTED
            | rustix::io::Errno::PROTO
            | rustix::io::Errno::NOMEM
            | rustix::io::Errno::NOBUFS
            | rustix::io::Errno::PERM,
        ) => Ok(AcceptOutcome::Transient),
        Err(err) => Err(ServerError::Accept(err.into())),
    }
}

fn handle_client(client: &Client, redeemer: &dyn Redeemer) -> ClientStep {
    let mut buf = [0u8; REQUEST_LEN];
    let mut iov = [IoSliceMut::new(&mut buf)];
    // Intentionally pass an empty ancillary control buffer so any fds sent by a client are
    // discarded by the kernel and never enter this process's file descriptor table.
    let mut empty_control = RecvAncillaryBuffer::new(&mut []);
    let received = match recvmsg(
        &client.fd,
        &mut iov,
        &mut empty_control,
        RecvFlags::DONTWAIT,
    ) {
        Ok(received) => received,
        Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => return ClientStep::Keep,
        Err(_) => return ClientStep::Drop,
    };

    if received.bytes == 0 {
        return ClientStep::Drop;
    }

    if received.flags.contains(ReturnFlags::TRUNC) || received.bytes != REQUEST_LEN {
        return send_error(&client.fd, Errno::EINVAL, ClientStep::Drop);
    }

    let request = match Request::decode(&buf) {
        Ok(request) => request,
        Err(DecodeError::ZeroToken) => {
            return send_error(&client.fd, Errno::EINVAL, ClientStep::Keep);
        }
        Err(
            DecodeError::WrongLength
            | DecodeError::UnsupportedVersion
            | DecodeError::UnknownOp
            | DecodeError::NonZeroReserved,
        ) => {
            return send_error(&client.fd, Errno::EINVAL, ClientStep::Drop);
        }
    };

    match request.op {
        Op::RedeemDmabuf => match redeemer.redeem_dmabuf(request.token, client.peer) {
            Ok((fd, size)) => send_fd(&client.fd, fd.as_fd(), size),
            Err(errno) => send_error(&client.fd, errno, ClientStep::Keep),
        },
        Op::RedeemSyncobj => match redeemer.redeem_syncobj(request.token, client.peer) {
            Ok(fd) => send_fd(&client.fd, fd.as_fd(), 0),
            Err(errno) => send_error(&client.fd, errno, ClientStep::Keep),
        },
    }
}

fn send_fd(socket: &OwnedFd, fd: BorrowedFd<'_>, size: u64) -> ClientStep {
    let frame = Reply { status: 0, size }.encode();
    let iov = [IoSlice::new(&frame)];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd];
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return ClientStep::Drop;
    }
    if send_reply(socket, &iov, &mut control) {
        ClientStep::Keep
    } else {
        ClientStep::Drop
    }
}

fn send_error(socket: &OwnedFd, errno: Errno, on_sent: ClientStep) -> ClientStep {
    let frame = Reply {
        status: errno.get(),
        size: 0,
    }
    .encode();
    let iov = [IoSlice::new(&frame)];
    let mut control = SendAncillaryBuffer::default();
    if send_reply(socket, &iov, &mut control) {
        on_sent
    } else {
        ClientStep::Drop
    }
}

fn send_reply(
    socket: &OwnedFd,
    iov: &[IoSlice<'_>],
    control: &mut SendAncillaryBuffer<'_, '_, '_>,
) -> bool {
    match sendmsg(
        socket,
        iov,
        control,
        SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
    ) {
        Ok(sent) => sent == iov.iter().map(|s| s.len()).sum::<usize>(),
        Err(_) => false,
    }
}
