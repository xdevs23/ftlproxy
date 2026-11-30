// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_guest::share::{self, Home, Homes, Sharing};
use ftlproxy_guest::wait::Target;
use ftlproxy_guest::{Backend, Wait};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::{Errno, Reply, Request, SessionId, SessionObject, ShareId};
use ftlproxy_xe::testing::{GEM_CREATE, VM_BIND, WAIT_USER_FENCE};
use zerocopy::FromBytes;

use super::file::{HomeVec, Ref};
use super::host::{Host, Lost, Shared, WATCH_REFUSED};
use super::{CREATOR, Caller, FIRST_ID, IMPORTER, Setup, bind, bind_op, gem_create, id};
use crate::tests::BASE;

struct Sharer<'a> {
    host: &'a mut Host,
    object: Ref,
    shares: &'a mut u64,
}

impl Backend for Sharer<'_> {
    fn session(&mut self) -> Result<SessionId, Errno> {
        self.host.session()
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        self.host.call(request, reply_len, wait)
    }

    fn wake(&mut self) {
        unreachable!("a share writes no user fence")
    }
}

impl Sharing for Sharer<'_> {
    type List = HomeVec;
    type Release = ();
    type Sessions = Lost;

    fn homes<T>(&mut self, f: impl FnOnce(&mut Homes<HomeVec, ()>, &Lost) -> T) -> T {
        f(&mut self.object.homes(), &self.host.lost)
    }

    fn new_share(&mut self) -> ShareId {
        *self.shares += 1;
        ShareId(*self.shares)
    }

    fn prepare_release(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn release(&mut self, (): (), exporter: SessionId, share: ShareId) {
        self.host.shared.push(Shared::Release(exporter, share));
    }

    fn cancel_release(&mut self, (): ()) {}

    fn prepare_home(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn keep(&mut self, home: Home<()>) -> Result<(), Errno> {
        let mut homes = self.object.homes();
        homes.add(home).map_err(|_| Errno::ENOMEM)
    }

    fn discard_home(&mut self, (): ()) {}
}

impl Setup {
    fn export(&mut self, handle: u32) -> Result<ShareId, Errno> {
        let object = self.file.handles[&handle].0.clone();
        self.host.session = self.file.session;
        let mut sharer = Sharer {
            host: &mut self.host,
            object,
            shares: &mut self.shares,
        };
        share::export(&mut sharer, Some(self.file.session.0))
    }

    fn import(&mut self, handle: u32) -> Result<u32, Errno> {
        let (object, size) = self.file.handles[&handle].clone();
        self.host.session = self.importer.session;
        let mut sharer = Sharer {
            host: &mut self.host,
            object: object.clone(),
            shares: &mut self.shares,
        };
        share::import(&mut sharer)?;
        Ok(self.importer.insert(object, size))
    }

    fn bound_object(
        &mut self,
        caller: Caller,
        vm: u32,
        handle: u32,
    ) -> Result<(SessionId, u32), Errno> {
        let mut args = bind(vm, bind_op(handle, 0x10_0000, 0x4000), 0);
        self.forward_by(caller, VM_BIND, &mut args)?;
        let sent = self.sent();
        let bound = DrmXeVmBind::read_from_bytes(&sent.args).unwrap();
        let op: DrmXeVmBindOp = zerocopy::transmute!(bound.anon_1);
        Ok((sent.session, op.obj))
    }
}

fn home(session: SessionId, raw: u32) -> SessionObject {
    SessionObject {
        session,
        object: id(raw),
    }
}

#[test]
fn a_shared_object_crosses_with_the_id_of_its_home_in_the_session_of_each_file() {
    let mut setup = Setup::new();
    let handle = setup.create(0x4000);
    let share = setup.export(handle).unwrap();
    let imported = setup.import(handle).unwrap();
    assert_eq!(
        setup.host.shared,
        [
            Shared::Export(home(CREATOR, FIRST_ID), share, Wait::Interruptible),
            Shared::Import(IMPORTER, share, Wait::Killable),
        ]
    );
    let vm = setup.vm_of(Caller::Importer, 0);
    assert_eq!(
        setup.bound_object(Caller::Importer, vm, imported),
        Ok((IMPORTER, FIRST_ID + 1))
    );
    let vm = setup.vm_of(Caller::Creator, 0);
    assert_eq!(
        setup.bound_object(Caller::Creator, vm, handle),
        Ok((CREATOR, FIRST_ID))
    );
}

#[test]
fn an_object_without_a_home_in_the_session_of_the_file_does_not_cross() {
    let mut setup = Setup::new();
    let handle = setup.create(0x4000);
    let (object, size) = setup.file.handles[&handle].clone();
    let foreign = setup.importer.insert(object, size);
    let vm = setup.vm_of(Caller::Importer, 0);
    let sent = setup.host.sent.len();
    assert_eq!(
        setup.bound_object(Caller::Importer, vm, foreign),
        Err(Errno::EINVAL)
    );
    assert_eq!(setup.host.sent.len(), sent, "the bind never left the guest");
}

#[test]
fn an_object_of_a_vm_is_neither_exported_nor_imported_as_the_driver_refuses_it() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let mut create = gem_create(0x1000, 1, DRM_XE_GEM_CPU_CACHING_WB);
    create.vm_id = vm;
    setup.forward(GEM_CREATE, &mut create).unwrap();
    assert_eq!(setup.export(create.handle), Err(Errno::EPERM));
    assert_eq!(setup.import(create.handle), Err(Errno::EPERM));
    assert_eq!(setup.host.shared, Vec::<Shared>::new());
    assert!(setup.importer.handles.is_empty());
    let shared = setup.create(0x1000);
    assert_eq!(setup.export(shared), Ok(ShareId(1)), "an object of no VM");
}

#[test]
fn a_wait_on_a_shared_object_watches_its_home_in_the_session_of_the_waiting_file() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let _imported = setup.import(handle).unwrap();
    let object = setup.file.handles[&handle].0.clone();
    setup.host.mapping = Some((BASE, object));
    setup.write_at_base(&[0u64; 2]);
    for (caller, watched) in [
        (Caller::Importer, home(IMPORTER, FIRST_ID + 1)),
        (Caller::Creator, home(CREATOR, FIRST_ID)),
    ] {
        let mut wait = DrmXeWaitUserFence {
            addr: BASE + 8,
            op: narrow(DRM_XE_UFENCE_WAIT_OP_EQ),
            value: 7,
            mask: u64::MAX,
            timeout: 1000,
            ..Default::default()
        };
        let waited = setup.forward_by(caller, WAIT_USER_FENCE, &mut wait);
        assert_eq!(waited, Err(WATCH_REFUSED));
        let Some(Target::Value { object, offset, .. }) = setup.host.watched.pop() else {
            panic!("the wait watches the value");
        };
        assert_eq!((object, offset), (watched, 8));
    }
}
