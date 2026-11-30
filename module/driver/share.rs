// SPDX-License-Identifier: GPL-2.0-only

use ftlproxy_guest::share::{Home, Sharing};
use ftlproxy_guest::{Backend, Wait};
use ftlproxy_wire::{Errno, Reply, Request, SessionId, ShareId, REPLY_LEN, SHARE_REQUEST_LEN};

use crate::errno::errno;
use crate::gem::{HomeVec, Kept, ObjectHomes, ObjectRef};
use crate::link::{Close, Link};

pub(crate) struct ObjectSharing<'a, B> {
    backend: B,
    object: &'a ObjectRef,
}

impl<'a, B: Backend> ObjectSharing<'a, B> {
    pub(crate) fn new(backend: B, object: &'a ObjectRef) -> Self {
        ObjectSharing { backend, object }
    }
}

impl<B: Backend> Backend for ObjectSharing<'_, B> {
    fn session(&mut self) -> Result<SessionId, Errno> {
        self.backend.session()
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        self.backend.call(request, reply_len, wait)
    }

    fn wake(&mut self) {
        self.backend.wake();
    }
}

impl<B: Backend> Sharing for ObjectSharing<'_, B> {
    type List = HomeVec;
    type Release = Close;
    type Sessions = Link;

    fn homes<T>(&mut self, f: impl FnOnce(&mut ObjectHomes, &Link) -> T) -> T {
        self.object.with_homes(f)
    }

    fn new_share(&mut self) -> ShareId {
        self.object.link().new_share()
    }

    fn prepare_release(&mut self) -> Result<Close, Errno> {
        let link = self.object.link();
        link.prepare_close(SHARE_REQUEST_LEN, REPLY_LEN)
            .map_err(errno)
    }

    fn release(&mut self, release: Close, exporter: SessionId, share: ShareId) {
        let request = Request::ReleaseShare { exporter, share };
        self.object.link().send_close(release, &request, None);
    }

    fn cancel_release(&mut self, release: Close) {
        self.object.link().cancel_close(release);
    }

    fn prepare_home(&mut self) -> Result<Kept, Errno> {
        self.object.prepare_home()
    }

    fn keep(&mut self, home: Home<Kept>) -> Result<(), Errno> {
        self.object.keep(home)
    }

    fn discard_home(&mut self, kept: Kept) {
        self.object.discard(kept);
    }
}
