// SPDX-License-Identifier: GPL-3.0-only

//! A stand-in driver for tests whose open files each own one implicit VM, which its queues and its
//! binds use: no ioctl of the driver creates a VM, and no struct of its queues or binds names one.
//!
//! [`StandIn`] is the registry, the guest driver and the host half of the driver. Its registry
//! states the completion of the VM of the file that [`StandIn::new`] gets, or none, which shows how
//! the forwarder refuses the calls of a driver whose walks name a VM that its files do not have.
//! [`uapi`] has its argument structs and commands.

use core::iter;

use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::drm::GemClose;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Completion, Feature, Ioctl, Operation, Registry, Visitor};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;
use zerocopy::IntoBytes;

use uapi::{
    GemCreate, IOCTL_ASYNC_VA, IOCTL_GEM_CREATE, IOCTL_GEM_INFO, IOCTL_MESSAGE, IOCTL_POINTER_TREE,
    IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY, IOCTL_QUEUE_WITH_OBJECT_CREATE, IOCTL_RECORD_SUBMIT,
    IOCTL_SPLIT_SUBMIT, IOCTL_SUBMIT, IOCTL_UNION_OP, IOCTL_VA,
};
use walks::{
    AsyncVaWalk, GemCreateWalk, GemInfoWalk, MessageWalk, PointerTreeWalk, QueueCreateWalk,
    QueueDestroyWalk, QueueWithObjectCreateWalk, RecordSubmitWalk, SplitSubmitWalk, SubmitWalk,
    UnionOpWalk, VaWalk,
};

pub use walks::{Refusal, SubmitRecords, SyncWalk};

mod host;
pub mod uapi;
mod walks;

/// The stand-in driver, whose files own the implicit VM whose work completes as `file_vm` states,
/// or own no VM for `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandIn {
    file_vm: Option<Completion>,
}

impl StandIn {
    /// The driver whose files own an implicit VM whose work completes as `file_vm` states, or no
    /// VM for `None`.
    #[must_use]
    pub const fn new(file_vm: Option<Completion>) -> StandIn {
        StandIn { file_vm }
    }
}

/// Defines `COMMANDS`, the table of the ioctls of the driver with their names, and
/// `driver_ioctls`, the same ioctls with their walks, from one list.
macro_rules! define_driver_ioctls {
    ($(Ioctl::$constructor:ident::<$walk:ty, $cmd:ident>() as $name:literal),* $(,)?) => {
        const COMMANDS: [Option<ftlproxy_uapi::Ioctl>; [$($name),*].len()] =
            ftlproxy_uapi::index_ioctls(&[$(ftlproxy_uapi::Ioctl::new($cmd, $name)),*]);

        fn driver_ioctls<V: Visitor>() -> impl Iterator<Item = Ioctl<V>> {
            [$(Ioctl::$constructor::<$walk, $cmd>()),*].into_iter()
        }
    };
}

define_driver_ioctls! {
    Ioctl::new::<GemCreateWalk, IOCTL_GEM_CREATE>() as c"GEM_CREATE",
    Ioctl::new::<QueueCreateWalk, IOCTL_QUEUE_CREATE>() as c"QUEUE_CREATE",
    Ioctl::new::<QueueDestroyWalk, IOCTL_QUEUE_DESTROY>() as c"QUEUE_DESTROY",
    Ioctl::new::<VaWalk, IOCTL_VA>() as c"VA",
    Ioctl::new::<SubmitWalk, IOCTL_SUBMIT>() as c"SUBMIT",
    Ioctl::new::<UnionOpWalk, IOCTL_UNION_OP>() as c"UNION_OP",
    Ioctl::new::<PointerTreeWalk, IOCTL_POINTER_TREE>() as c"POINTER_TREE",
    Ioctl::new::<RecordSubmitWalk, IOCTL_RECORD_SUBMIT>() as c"RECORD_SUBMIT",
    Ioctl::caller_sized::<MessageWalk, IOCTL_MESSAGE>() as c"MESSAGE",
    Ioctl::new::<SplitSubmitWalk, IOCTL_SPLIT_SUBMIT>() as c"SPLIT_SUBMIT",
    Ioctl::new::<AsyncVaWalk, IOCTL_ASYNC_VA>() as c"ASYNC_VA",
    Ioctl::new::<GemInfoWalk, IOCTL_GEM_INFO>() as c"GEM_INFO",
    Ioctl::new::<QueueWithObjectCreateWalk, IOCTL_QUEUE_WITH_OBJECT_CREATE>()
        as c"QUEUE_WITH_OBJECT_CREATE",
}

impl Registry for StandIn {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        let gem_close = Ioctl::new::<GemClose, DRM_IOCTL_GEM_CLOSE>();
        iter::once(gem_close)
            .chain(driver_ioctls())
            .find(|ioctl| ioctl.nr() == nr)
    }

    fn file_vm(&self) -> Option<Completion> {
        self.file_vm
    }
}

impl FileRegistry for StandIn {}

impl Policy for StandIn {
    fn check_use(&self, _: &dyn Feature) -> Result<(), UseDenied> {
        Ok(())
    }

    fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
        None
    }
}

impl Driver for StandIn {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &COMMANDS
    }

    fn forwards(&self, nr: u32) -> bool {
        nr == ioc_nr(DRM_IOCTL_GEM_CLOSE)
            || COMMANDS.iter().flatten().any(|command| command.nr == nr)
    }

    fn local(&self, _: u32, _: &mut [u8], _: &mut dyn GuestServices) -> Option<Result<(), Errno>> {
        None
    }

    fn rewrite(&self, _: Operation) -> Option<&'static Rewrite> {
        None
    }

    fn create_memory_object(
        &self,
        size: u64,
        _: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        let mut args = GemCreate {
            size,
            ..GemCreate::default()
        };
        create(ioc_nr(IOCTL_GEM_CREATE), args.as_mut_bytes())?;
        ObjectId::new(args.handle).ok_or(Errno::EIO)
    }
}
