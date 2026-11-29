// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{File, OpenOptions};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use rustix::process::{PidfdFlags, PidfdGetfdFlags, getpid, pidfd_getfd, pidfd_open};
use vhost::VhostBackend;
use vhost::vhost_user::message::VhostUserMMap;
use vhost::vhost_user::{
    self, FrontendReqHandler, HandlerResult, VhostUserFrontend, VhostUserFrontendReqHandler,
};

use ftlproxy_mutex_lock::lock;

use super::driver::Driver;

#[derive(Debug)]
pub(super) enum Shmem {
    Map { offset: u64, len: u64, file: File },
    Unmap { offset: u64, len: u64 },
}

struct Messages(Mutex<Sender<Shmem>>);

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
    fn shmem_map(&self, request: &VhostUserMMap, fd: &dyn AsRawFd) -> HandlerResult<u64> {
        let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let (offset, len) = (request.shm_offset, request.len);
        lock(&self.0)
            .send(Shmem::Map { offset, len, file })
            .unwrap();
        Ok(0)
    }

    fn shmem_unmap(&self, request: &VhostUserMMap) -> HandlerResult<u64> {
        let (offset, len) = (request.shm_offset, request.len);
        lock(&self.0).send(Shmem::Unmap { offset, len }).unwrap();
        Ok(0)
    }
}

impl Driver {
    pub(super) fn backend_channel(&mut self) -> Receiver<Shmem> {
        let (sender, receiver) = mpsc::channel();
        let messages = Arc::new(Messages(Mutex::new(sender)));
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
