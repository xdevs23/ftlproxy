// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use ftlproxy_executor::{CallError, Events, Executor, Session};
use ftlproxy_mutex_lock::lock;
use ftlproxy_thread_join::join;
use ftlproxy_wire::session::{
    ExportId, FromHost, SessionEvent, SessionOpen, SessionReply, SessionRequest,
};
use ftlproxy_wire::{
    ClientToken, ControlReply, ControlRequest, DeviceIdentity, EXECUTOR_PROTOCOL_VERSION, Errno,
    Health, Reply, RequestId, SessionId, Status,
};

use crate::ConnectError;
use crate::link::{Address, Link, unanswered};

pub struct Remote {
    address: Address,
    control: Mutex<Link>,
    client: ClientToken,
    device: DeviceIdentity<Vec<u8>>,
}

impl Remote {
    /// # Errors
    ///
    /// Fails with [`ConnectError`].
    pub fn connect(address: Address) -> Result<Remote, ConnectError> {
        let control = Mutex::new(address.connect().map_err(ConnectError::Connect)?);
        let (client, device) = say_hello(&control).map_err(|errno| match errno {
            Errno::EPROTO => ConnectError::OtherProtocolVersion,
            errno => ConnectError::Hello(errno),
        })?;
        Ok(Remote {
            address,
            control,
            client,
            device,
        })
    }

    /// # Errors
    ///
    /// Fails with the error number of the status request.
    pub fn status(&self) -> Result<Status, Errno> {
        control(
            &self.control,
            &ControlRequest::Status,
            |reply| match reply {
                ControlReply::Status(status) => Some(status),
                _ => None,
            },
        )
    }
}

fn control<T>(
    link: &Mutex<Link>,
    request: &ControlRequest,
    read: impl FnOnce(ControlReply<&mut [u8]>) -> Option<T>,
) -> Result<T, Errno> {
    let mut link = lock(link);
    let (id, mut frame) = link
        .request(|id, frame| request.encode(id, frame))
        .map_err(|_| Errno::ECANCELED)?;
    match ControlReply::decode(&mut frame) {
        Ok((answered, ControlReply::Failed(errno))) if answered == id => Err(errno),
        Ok((answered, reply)) if answered == id => read(reply).ok_or(Errno::EIO),
        _ => Err(Errno::EIO),
    }
}

fn say_hello(link: &Mutex<Link>) -> Result<(ClientToken, DeviceIdentity<Vec<u8>>), Errno> {
    let hello = ControlRequest::Hello {
        version: EXECUTOR_PROTOCOL_VERSION,
    };
    control(link, &hello, |reply| match reply {
        ControlReply::Device { client, device } => Some((client, device.into_owned())),
        _ => None,
    })
}

impl Executor for Remote {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(self.device.clone())
    }

    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno> {
        let mut link = self.address.connect().map_err(|_| Errno::ECANCELED)?;
        let open = SessionOpen {
            client: self.client,
        };
        let id = match request(&mut link, open).map_err(|_| Errno::ECANCELED)? {
            Reply::SessionOpened { session } => session,
            Reply::Failed(errno) => return Err(errno),
            _ => return Err(Errno::EIO),
        };
        let reading = link.try_clone().map_err(|_| Errno::ECANCELED)?;
        let (replies, answers) = mpsc::channel();
        let (sent, received) = mpsc::channel();
        let handler = thread::Builder::new()
            .name(format!("session {} events", id.0))
            .spawn(move || received.into_iter().for_each(|event| events(event)))
            .map_err(|_| Errno::ENOMEM)?;
        let reader = thread::Builder::new()
            .name(format!("session {} reader", id.0))
            .spawn(move || read_session(reading, &replies, &sent))
            .map_err(|_| Errno::ENOMEM)?;
        Ok(Box::new(RemoteSession {
            id,
            link,
            answers,
            threads: vec![reader, handler],
            lost: false,
        }))
    }

    fn health(&self) -> Health {
        self.status().map_or(Health::Lost, |status| status.health)
    }

    fn replies(&self) -> bool {
        true
    }

    fn runs_work(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        let release = ControlRequest::ReleaseExport(export);
        control(&self.control, &release, |reply| match reply {
            ControlReply::Released => Some(()),
            _ => None,
        })
    }
}

fn request(link: &mut Link, open: SessionOpen) -> io::Result<Reply<Vec<u8>>> {
    let (id, mut frame) = link.request(|id, frame| open.encode(id, frame))?;
    match Reply::decode(&mut frame) {
        Ok((answered, reply)) if answered == id => Ok(reply.into_owned()),
        _ => Err(unanswered()),
    }
}

type Answer = (RequestId, Result<SessionReply<Vec<u8>>, Errno>);

fn read_session(mut link: Link, replies: &Sender<Answer>, events: &Sender<SessionEvent>) {
    while let Ok(Some(mut frame)) = link.receive() {
        match FromHost::decode(&mut frame) {
            Ok(FromHost::Reply(id, reply)) => {
                if replies
                    .send((id, reply.map(SessionReply::into_owned)))
                    .is_err()
                {
                    return;
                }
            }
            Ok(FromHost::Event(event)) => {
                if events.send(event).is_err() {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

struct RemoteSession {
    id: SessionId,
    link: Link,
    answers: Receiver<Answer>,
    threads: Vec<JoinHandle<()>>,
    lost: bool,
}

impl Session for RemoteSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        if !self.lost {
            let sent = self
                .link
                .send_request(|id, frame| request.encode(id, frame));
            if let Ok(id) = sent
                && let Ok((answered, reply)) = self.answers.recv()
                && answered == id
            {
                return reply.map_err(CallError::Refused);
            }
            self.lost = true;
            let _shut_already = self.link.shutdown();
        }
        Err(CallError::Lost)
    }
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        let _shut_already = self.link.finish_sending();
        self.threads.drain(..).for_each(join);
    }
}
