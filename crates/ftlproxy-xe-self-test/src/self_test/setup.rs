// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::num::NonZeroU32;

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_core::rewrite::Malformed;
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_EXEC_QUEUE_CREATE, DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_GEM_CREATE,
    DRM_IOCTL_XE_VM_BIND, DRM_IOCTL_XE_VM_CREATE, DRM_IOCTL_XE_VM_DESTROY,
    DRM_XE_DEVICE_QUERY_ENGINES, DRM_XE_DEVICE_QUERY_GT_LIST, DRM_XE_GEM_CPU_CACHING_WB,
    DRM_XE_VM_BIND_OP_MAP, DRM_XE_VM_BIND_OP_UNMAP, DrmXeEngineClassInstance, DrmXeExecQueueCreate,
    DrmXeExecQueueDestroy, DrmXeGemCreate, DrmXeVmBind, DrmXeVmBindOp, DrmXeVmCreate,
    DrmXeVmDestroy,
};
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm, VmId};
use ftlproxy_xe::exec::engine_class;
use ftlproxy_xe_host::query;
use zerocopy::IntoBytes;

use super::failure::StepFailure;
use super::ioctl::NO_EXTENSIONS;
use super::region::{Region, placement};
use super::{ADDRESS, Engine, SIZE, SelfTest};

#[derive(Clone, Copy, Debug)]
pub(super) struct Vm(pub(super) u32);

#[derive(Clone, Copy, Debug)]
pub(super) enum Bind {
    Map {
        object: ObjectId,
        addr: u64,
        pat_index: u16,
    },
    Unmap {
        addr: u64,
    },
}

pub(super) enum Found {
    Opened {
        render: String,
        driver: String,
        session: u32,
    },
    Engine(DrmXeEngineClassInstance),
    Memory {
        instance: u16,
    },
    Vm(Vm),
    BindQueue {
        vm: Vm,
        queue: QueueId,
    },
    Object(ObjectId),
    Bound(Bind),
    Queue {
        queue: QueueId,
        engine: DrmXeEngineClassInstance,
    },
    TornDown {
        vm: Vm,
        object: ObjectId,
        queue: QueueId,
    },
}

impl From<Found> for super::Found {
    fn from(found: Found) -> super::Found {
        super::Found::Setup(found)
    }
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let engine = |f: &mut fmt::Formatter<'_>, engine: &DrmXeEngineClassInstance| {
            write!(
                f,
                "class {} instance {} of GT {}",
                engine.engine_class, engine.engine_instance, engine.gt_id
            )
        };
        match self {
            Found::Opened {
                render,
                driver,
                session,
            } => write!(f, "{render} with driver {driver}, session {session}"),
            Found::Engine(instance) => engine(f, instance),
            Found::Memory { instance } => write!(f, "region instance {instance}"),
            Found::Vm(Vm(vm)) => write!(f, "vm {vm}"),
            Found::BindQueue { vm: Vm(vm), queue } => {
                write!(f, "default bind queue {queue} of vm {vm}")
            }
            Found::Object(object) => {
                write!(f, "object {object} of {SIZE} bytes in system memory")
            }
            Found::Bound(Bind::Map {
                object,
                addr,
                pat_index,
            }) => write!(f, "object {object} at {addr:#x} with PAT index {pat_index}"),
            Found::Bound(Bind::Unmap { addr }) => write!(f, "{addr:#x} is unmapped"),
            Found::Queue {
                queue,
                engine: instance,
            } => {
                write!(f, "queue {queue} on engine ")?;
                engine(f, instance)
            }
            Found::TornDown {
                vm: Vm(vm),
                object,
                queue,
            } => write!(f, "queue {queue}, object {object} and vm {vm} are gone"),
        }
    }
}

impl SelfTest<'_> {
    pub(super) fn vm(&mut self) -> Result<(Vm, super::Found), StepFailure> {
        let create = DrmXeVmCreate::default();
        let vm = Vm(self.call(DRM_IOCTL_XE_VM_CREATE, &create, &[])?.args.vm_id);
        Ok((vm, Found::Vm(vm).into()))
    }

    pub(super) fn bind_queue(&mut self, vm: Vm) -> Result<((), super::Found), StepFailure> {
        let queue =
            (self.session.default_bind_queue(vm_id(vm)?)).map_err(StepFailure::BindQueueRefused)?;
        Ok(((), Found::BindQueue { vm, queue }.into()))
    }

    pub(super) fn object(
        &mut self,
        placement: u32,
    ) -> Result<(ObjectId, super::Found), StepFailure> {
        let create = DrmXeGemCreate {
            size: SIZE,
            placement,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
            ..Default::default()
        };
        let created = self.call(DRM_IOCTL_XE_GEM_CREATE, &create, &[NO_EXTENSIONS])?;
        let object = ObjectId::new(created.args.handle).ok_or(StepFailure::ObjectIdZero)?;
        Ok((object, Found::Object(object).into()))
    }

    pub(super) fn queue(
        &mut self,
        vm: Vm,
        instance: DrmXeEngineClassInstance,
    ) -> Result<(QueueId, super::Found), StepFailure> {
        let create = DrmXeExecQueueCreate {
            width: 1,
            num_placements: 1,
            vm_id: vm.0,
            ..Default::default()
        };
        let sent = [NO_EXTENSIONS, instance.as_bytes()];
        let created = self.call(DRM_IOCTL_XE_EXEC_QUEUE_CREATE, &create, &sent)?;
        let queue = created
            .args
            .exec_queue_id
            .try_into()
            .map(QueueId)
            .map_err(|_| StepFailure::QueueIdZero)?;
        let found = Found::Queue {
            queue,
            engine: instance,
        };
        Ok((queue, found.into()))
    }

    pub(super) fn teardown(
        &mut self,
        vm: Vm,
        object: ObjectId,
        queue: QueueId,
    ) -> Result<((), super::Found), StepFailure> {
        let destroy = DrmXeExecQueueDestroy {
            exec_queue_id: queue.0.get(),
            ..Default::default()
        };
        let _destroyed = self.call(DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, &destroy, &[])?;
        let close = GemCloseArgs {
            handle: object.get(),
            pad: 0,
        };
        let _closed = self.call(DRM_IOCTL_GEM_CLOSE, &close, &[])?;
        let destroy = DrmXeVmDestroy {
            vm_id: vm.0,
            ..Default::default()
        };
        let _destroyed = self.call(DRM_IOCTL_XE_VM_DESTROY, &destroy, &[])?;
        Ok(((), Found::TornDown { vm, object, queue }.into()))
    }

    pub(super) fn engine(
        &mut self,
        engine: Engine,
    ) -> Result<(DrmXeEngineClassInstance, super::Found), StepFailure> {
        let data = self.query(DRM_XE_DEVICE_QUERY_ENGINES)?;
        let instance = query::engines(&data)
            .map_err(|Malformed| StepFailure::EnginesMalformed)?
            .find(|instance| engine_class(instance.engine_class) == engine.class())
            .ok_or(StepFailure::EngineMissing(engine))?;
        Ok((instance, Found::Engine(instance).into()))
    }

    pub(super) fn bind_object(
        &mut self,
        vm: Vm,
        object: ObjectId,
        pat_override: Option<u16>,
    ) -> Result<(u16, super::Found), StepFailure> {
        let pat_index = pat_override.map_or_else(|| self.coherent_pat(), Ok)?;
        let map = Bind::Map {
            object,
            addr: ADDRESS,
            pat_index,
        };
        let ((), found) = self.bind(vm, map)?;
        Ok((pat_index, found))
    }

    fn coherent_pat(&mut self) -> Result<u16, StepFailure> {
        query::coherent_pat(&self.query(DRM_XE_DEVICE_QUERY_GT_LIST)?)
            .map_err(StepFailure::PatIndexUnknown)
    }

    pub(super) fn system_memory(&mut self) -> Result<(u32, super::Found), StepFailure> {
        let region = self
            .region(Region::System)?
            .ok_or(StepFailure::SystemMemoryMissing)?;
        let found = Found::Memory {
            instance: region.instance,
        };
        Ok((placement(&region)?, found.into()))
    }

    pub(super) fn bind(&mut self, vm: Vm, bind: Bind) -> Result<((), super::Found), StepFailure> {
        let mut call = DrmXeVmBind {
            vm_id: vm.0,
            num_binds: 1,
            ..Default::default()
        };
        let operation: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut call.anon_1);
        operation.range = SIZE;
        match bind {
            Bind::Map {
                object,
                addr,
                pat_index,
            } => {
                (operation.op, operation.obj) = (DRM_XE_VM_BIND_OP_MAP, object.get());
                (operation.addr, operation.pat_index) = (addr, pat_index);
            }
            Bind::Unmap { addr } => {
                (operation.op, operation.addr) = (DRM_XE_VM_BIND_OP_UNMAP, addr);
            }
        }
        let _bound = self.call(DRM_IOCTL_XE_VM_BIND, &call, &[])?;
        Ok(((), Found::Bound(bind).into()))
    }
}

pub(super) fn vm_id(vm: Vm) -> Result<SessionVm, StepFailure> {
    let created = NonZeroU32::new(vm.0)
        .map(VmId)
        .ok_or(StepFailure::VmIdZero)?;
    Ok(SessionVm::Created(created))
}
