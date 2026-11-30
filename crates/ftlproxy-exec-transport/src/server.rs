// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use ftlproxy_executor::{CallError, Events, Executor};
use ftlproxy_log::{Event, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_uapi::linux;
use ftlproxy_wire::session::{FromHost, SessionOpen, SessionReply, SessionRequest};
use ftlproxy_wire::{
    ControlReply, ControlRequest, EXECUTOR_PROTOCOL_VERSION, Errno, Reply, RequestId, Status,
    WireError,
};
use vsock::{VMADDR_CID_ANY, VsockListener};

use crate::clients::{Client, Clients, Registered};
use crate::link::{Link, Stream};

pub struct Listener(Listening);

enum Listening {
    Vsock {
        listener: VsockListener,
        allowed: Vec<u32>,
    },
    Tcp(TcpListener),
}

enum Accepted {
    Allowed(Stream, String),
    Refused(String),
}

impl Listener {
    /// # Errors
    ///
    /// Fails when the socket cannot be created or bound.
    pub fn vsock(port: u32, allowed: Vec<u32>) -> io::Result<Listener> {
        let listener = VsockListener::bind_with_cid_port(VMADDR_CID_ANY, port)?;
        Ok(Listener(Listening::Vsock { listener, allowed }))
    }

    /// # Errors
    ///
    /// Fails when the socket cannot be created or bound.
    pub fn loopback_tcp(port: u16) -> io::Result<Listener> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        Ok(Listener(Listening::Tcp(listener)))
    }

    fn accept(&self) -> io::Result<Accepted> {
        match &self.0 {
            Listening::Vsock { listener, allowed } => {
                let (stream, peer) = listener.accept()?;
                Ok(if allowed.contains(&peer.cid()) {
                    Accepted::Allowed(Box::new(stream), peer.to_string())
                } else {
                    Accepted::Refused(peer.to_string())
                })
            }
            Listening::Tcp(listener) => {
                let (stream, peer) = listener.accept()?;
                stream.set_nodelay(true)?;
                Ok(Accepted::Allowed(Box::new(stream), peer.to_string()))
            }
        }
    }

    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn tcp(&self) -> &TcpListener {
        match &self.0 {
            Listening::Tcp(listener) => listener,
            Listening::Vsock { .. } => unreachable!("the tests listen on TCP"),
        }
    }
}

impl fmt::Display for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Listening::Vsock { listener, allowed } => {
                let port = listener.local_addr().map_err(|_| fmt::Error)?.port();
                write!(f, "vsock port {port} for the context ids {allowed:?}")
            }
            Listening::Tcp(listener) => {
                let address = listener.local_addr().map_err(|_| fmt::Error)?;
                write!(f, "tcp {address} for every process of this machine")
            }
        }
    }
}

pub struct Server {
    executor: Arc<dyn Executor>,
    version: u32,
    log: Arc<Log>,
    sessions: Sessions,
    clients: Clients,
}

impl Server {
    pub fn new(executor: Arc<dyn Executor>, version: u32, log: Arc<Log>) -> Server {
        Server {
            executor,
            version,
            log,
            sessions: Sessions::default(),
            clients: Clients::default(),
        }
    }

    pub fn serve(&self, listener: &Listener) -> io::Error {
        thread::scope(|scope| {
            loop {
                let (stream, peer) = match listener.accept() {
                    Ok(Accepted::Allowed(stream, peer)) => (stream, peer),
                    Ok(Accepted::Refused(peer)) => {
                        self.log.write(Event::PeerRefused { peer });
                        continue;
                    }
                    Err(error) if broken(&error) => return error,
                    Err(error) => {
                        let error = error.to_string();
                        self.log.write(Event::AcceptFailed { error });
                        continue;
                    }
                };
                let thread = thread::Builder::new().spawn_scoped(scope, || {
                    let ended = panic::catch_unwind(AssertUnwindSafe(|| {
                        self.connection(Link::new(stream), &peer)
                    }));
                    let error = match ended {
                        Ok(Ok(())) => return,
                        Ok(Err(error)) => error.to_string(),
                        Err(_) => "the connection panicked".into(),
                    };
                    self.log.write(Event::ConnectionFailed { peer, error });
                });
                if let Err(error) = thread {
                    let error = format!("no thread: {error}");
                    self.log.write(Event::AcceptFailed { error });
                }
            }
        })
    }

    fn connection(&self, mut link: Link, peer: &str) -> io::Result<()> {
        let Some(mut first) = link.receive()? else {
            return Ok(());
        };
        if ControlRequest::decode(&mut first).is_ok() {
            let peer = peer.to_owned();
            self.log.write(Event::ControlStream { peer });
            return self.control(link, first);
        }
        let (id, SessionOpen { client }) = SessionOpen::decode(&mut first).map_err(invalid)?;
        match self.clients.get(client) {
            Some(client) => self.session(link, id, &client, peer),
            None => answer::<Vec<u8>>(&mut link, id, Err(Errno::EACCES)),
        }
    }

    fn control(&self, mut link: Link, mut frame: Vec<u8>) -> io::Result<()> {
        let mut registered: Option<Registered<'_>> = None;
        loop {
            let (id, request) = ControlRequest::decode(&mut frame).map_err(invalid)?;
            let reply = match request {
                ControlRequest::Hello { version } if version != EXECUTOR_PROTOCOL_VERSION => {
                    ControlReply::Failed(Errno::EPROTO)
                }
                ControlRequest::Hello { .. } => self.hello(&mut registered),
                ControlRequest::Status => ControlReply::Status(Status {
                    version: self.version,
                    sessions: self.sessions.count(),
                    health: self.executor.health(),
                }),
                ControlRequest::ReleaseExport(export) => {
                    let client = registered.as_ref().map(Registered::client);
                    let released =
                        client.map_or(Err(Errno::ENOENT), |client| client.release(export));
                    released.map_or_else(ControlReply::Failed, |()| ControlReply::Released)
                }
            };
            link.send(|out| reply.encode(id, out))?;
            let Some(next) = link.receive()? else {
                return Ok(());
            };
            frame = next;
        }
    }

    fn hello<'s>(&'s self, registered: &mut Option<Registered<'s>>) -> ControlReply<Vec<u8>> {
        let device = match self.executor.identity() {
            Ok(device) => device,
            Err(errno) => return ControlReply::Failed(errno),
        };
        let client = match registered {
            Some(registered) => registered,
            None => match self
                .clients
                .register(self.executor.clone(), self.log.clone())
            {
                Ok(new) => registered.insert(new),
                Err(errno) => return ControlReply::Failed(errno),
            },
        };
        ControlReply::Device {
            client: client.token(),
            device,
        }
    }

    fn session(
        &self,
        mut link: Link,
        id: RequestId,
        client: &Client,
        peer: &str,
    ) -> io::Result<()> {
        let writer = Arc::new(Mutex::new(link.try_clone()?));
        let events: Events = {
            let writer = writer.clone();
            Arc::new(move |event| {
                let event = FromHost::<&[u8]>::Event(event);
                let _broken = lock(&writer).send(|out| event.encode(out));
            })
        };
        let _shut_after_the_session = ShutDown(link.try_clone()?);
        let _open_until_the_session_ends = self.sessions.open();
        let mut session = match self.executor.open(events) {
            Ok(session) => session,
            Err(errno) => return answer::<Vec<u8>>(&mut link, id, Err(errno)),
        };
        let (peer, session_id) = (peer.to_owned(), session.id());
        self.log.write(Event::SessionStream {
            peer,
            session: session_id.0,
        });
        let opened = Reply::SessionOpened {
            session: session_id,
        };
        answer::<Vec<u8>>(&mut lock(&writer), id, Ok(opened))?;
        while let Some(mut frame) = link.receive()? {
            let (id, request) = SessionRequest::decode(&mut frame).map_err(invalid)?;
            let reply = match request {
                SessionRequest::Import(export) if !client.holds(export) => Err(Errno::ENOENT),
                request => match session.run(request.shared()) {
                    Ok(SessionReply::Exported(export)) => {
                        client.hold(export).map(|()| SessionReply::Exported(export))
                    }
                    Ok(reply) => Ok(reply),
                    Err(CallError::Lost) => return Ok(()),
                    Err(refused) => Err(refused.errno()),
                },
            };
            let reply = FromHost::Reply(id, reply);
            lock(&writer).send(|out| reply.encode(out))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn open_sessions(&self) -> u32 {
        self.sessions.count()
    }

    #[cfg(test)]
    pub(crate) fn await_sessions(&self, count: u32) {
        let sessions = lock(&self.sessions.count);
        drop(
            self.sessions
                .changed
                .wait_while(sessions, |sessions| *sessions != count),
        );
    }
}

struct ShutDown(Link);

impl Drop for ShutDown {
    fn drop(&mut self) {
        let _shut_already = self.0.shutdown();
    }
}

fn broken(error: &io::Error) -> bool {
    let raw = error.raw_os_error().map(i32::unsigned_abs);
    [linux::EBADF, linux::EINVAL].map(Some).contains(&raw)
}

fn answer<B: AsRef<[u8]>>(
    link: &mut Link,
    id: RequestId,
    reply: Result<Reply<B>, Errno>,
) -> io::Result<()> {
    link.send(|out| match reply {
        Ok(reply) => reply.encode(id, out),
        Err(errno) => Reply::<&[u8]>::Failed(errno).encode(id, out),
    })
}

fn invalid(_: WireError) -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Default)]
struct Sessions {
    count: Mutex<u32>,
    changed: Condvar,
}

impl Sessions {
    fn count(&self) -> u32 {
        *lock(&self.count)
    }

    fn open(&self) -> Open<'_> {
        *lock(&self.count) += 1;
        self.changed.notify_all();
        Open(self)
    }
}

struct Open<'a>(&'a Sessions);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        *lock(&self.0.count) -= 1;
        self.0.changed.notify_all();
    }
}
