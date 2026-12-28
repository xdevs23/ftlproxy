// SPDX-License-Identifier: GPL-3.0-only

use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use rustix::process::{PidfdFlags, PidfdGetfdFlags, getpid, pidfd_getfd, pidfd_open};
use vhost::VhostBackend;
use vhost::vhost_user::message::{VhostUserMMap, VhostUserMMapFlags};
use vhost::vhost_user::{
    self, FrontendReqHandler, HandlerResult, VhostUserFrontend, VhostUserFrontendReqHandler,
};

use ftlproxy_mutex_lock::lock;

use super::driver::Driver;

#[derive(Clone, Copy, Debug)]
pub(super) enum Shmem {
    Map {
        offset: u64,
        len: u64,
        writable: bool,
    },
    Unmap {
        offset: u64,
        len: u64,
    },
}

struct Messages {
    sent: Mutex<Sender<Shmem>>,
    held_unmap_replies: Option<Mutex<Receiver<()>>>,
}

pub(super) struct HeldUnmapReplies(Sender<()>);

impl HeldUnmapReplies {
    pub(super) fn release_one(&self) {
        self.0.send(()).unwrap();
    }
}

pub(super) struct BackendRequests {
    socket: UnixStream,
    handling: thread::JoinHandle<vhost_user::Error>,
}

impl BackendRequests {
    fn socket_of(handler: &FrontendReqHandler<Messages>) -> UnixStream {
        let process = pidfd_open(getpid(), PidfdFlags::empty()).unwrap();
        UnixStream::from(
            pidfd_getfd(process, handler.as_raw_fd(), PidfdGetfdFlags::empty()).unwrap(),
        )
    }

    pub(super) fn end(self) {
        self.socket.shutdown(Shutdown::Read).unwrap();
        match self.handling.join() {
            _ if thread::panicking() => {}
            Ok(failed_read) => assert!(
                matches!(failed_read, vhost_user::Error::Disconnected),
                "the channel of the backend broke: {failed_read}"
            ),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

impl VhostUserFrontendReqHandler for Messages {
    fn shmem_map(&self, request: &VhostUserMMap, _: &dyn AsRawFd) -> HandlerResult<u64> {
        let (offset, len) = (request.shm_offset, request.len);
        let writable = request.flags == VhostUserMMapFlags::WRITABLE.bits();
        let map = Shmem::Map {
            offset,
            len,
            writable,
        };
        lock(&self.sent).send(map).unwrap();
        Ok(0)
    }

    fn shmem_unmap(&self, request: &VhostUserMMap) -> HandlerResult<u64> {
        let (offset, len) = (request.shm_offset, request.len);
        lock(&self.sent).send(Shmem::Unmap { offset, len }).unwrap();
        if let Some(held) = &self.held_unmap_replies {
            lock(held).recv().unwrap();
        }
        Ok(0)
    }
}

impl Driver {
    pub(super) fn backend_channel(&mut self) -> Receiver<Shmem> {
        self.open_backend_channel(None)
    }

    pub(super) fn backend_channel_holding_unmaps(&mut self) -> (Receiver<Shmem>, HeldUnmapReplies) {
        let (release, held) = mpsc::channel();
        let shmem = self.open_backend_channel(Some(Mutex::new(held)));
        (shmem, HeldUnmapReplies(release))
    }

    fn open_backend_channel(
        &mut self,
        held_unmap_replies: Option<Mutex<Receiver<()>>>,
    ) -> Receiver<Shmem> {
        let (sender, receiver) = mpsc::channel();
        let messages = Arc::new(Messages {
            sent: Mutex::new(sender),
            held_unmap_replies,
        });
        let mut handler = FrontendReqHandler::new(messages).unwrap();
        handler.set_reply_ack_flag(true);
        self.frontend
            .set_backend_request_fd(&handler.get_tx_raw_fd())
            .unwrap();
        let _features_reply_only_orders_the_channel = self.frontend.get_features().unwrap();
        let socket = BackendRequests::socket_of(&handler);
        let handling = thread::spawn(move || {
            loop {
                if let Err(failed_read) = handler.handle_request() {
                    break failed_read;
                }
            }
        });
        self.backend_requests = Some(BackendRequests { socket, handling });
        receiver
    }
}
