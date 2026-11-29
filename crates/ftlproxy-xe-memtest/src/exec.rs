// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::ptr;

use ftlproxy_uapi::drm::{
    DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_WAIT, DrmSyncobjCreate, DrmSyncobjDestroy,
    DrmSyncobjWait, SYNCOBJ_WAIT_NO_DEADLINE,
};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_EXEC, DRM_IOCTL_XE_EXEC_QUEUE_CREATE, DRM_IOCTL_XE_WAIT_USER_FENCE,
    DRM_XE_DEVICE_QUERY_ENGINES, DRM_XE_ENGINE_CLASS_COMPUTE, DRM_XE_ENGINE_CLASS_RENDER,
    DRM_XE_SYNC_FLAG_SIGNAL, DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_TYPE_USER_FENCE,
    DRM_XE_UFENCE_WAIT_OP_EQ, DrmXeEngineClassInstance, DrmXeExec, DrmXeExecQueueCreate,
    DrmXeExecQueueDestroy, DrmXeSync, DrmXeWaitUserFence,
};
use ftlproxy_xe::wait::WAIT_USER_FENCE_FOREVER;
use ftlproxy_xe_host::commands::{MI_BATCH_BUFFER_END, MI_NOOP, store_data_imm};

use crate::error::MemtestError;
use crate::handle::Handle;
use crate::mapping::Mapping;
use crate::object::Object;
use crate::report::{Failed, Got, Step, StepKind, failed};
use crate::{ADDRESS, Cli, SECOND_ADDRESS, bind, ioctl, query, unbind};

const BATCH_ADDRESS: u64 = 0x3a_0000;
const STORED: usize = 256;
const FENCE: u64 = 512;
const SYSTEM_VALUE: u32 = 0x5e1f_7e57;
const VRAM_VALUE: u32 = 0x7a3d_c0de;
const DONE: u64 = 0x0d0e_0000_0000_0001;

pub(crate) fn exec_twice(
    cli: &Cli,
    file: &File,
    vm: u32,
    pat_index: u16,
    vram: u32,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let objects = [
        Object::create(cli, None, file, 0, steps)?,
        Object::create(cli, Some(vram), file, 1, steps)?,
        Object::create(cli, None, file, 2, steps)?,
    ];
    let [system, vram, batch] = &objects;
    let batch_len = write_batch(&batch.mapping);
    let written = Got::Bytes {
        offset: 0,
        len: batch_len,
    };
    steps.push(Step::new(StepKind::WriteBatch, written));
    let addresses = [ADDRESS, SECOND_ADDRESS, BATCH_ADDRESS];
    for (object, address) in objects.iter().zip(addresses) {
        bind(file, vm, pat_index, object, address, steps)?;
    }
    let queue = queue_create(file, vm, steps)?;
    run_syncobj_exec(file, queue.id(), system, vram, steps)?;
    run_user_fence_exec(file, queue.id(), system, vram, steps)?;
    queue.destroy(steps)?;
    for (object, address) in objects.iter().zip(addresses) {
        unbind(file, vm, address, object.size, steps)?;
    }
    for object in objects {
        object.close(steps)?;
    }
    Ok(())
}

fn run_syncobj_exec(
    file: &File,
    queue: u32,
    system: &Object,
    vram: &Object,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let mut create = DrmSyncobjCreate::default();
    ioctl(file, DRM_IOCTL_SYNCOBJ_CREATE, &mut create).map_err(failed(StepKind::SyncobjCreate))?;
    let syncobj = create.handle;
    let syncobj_handle = Handle::<DrmSyncobjDestroy>::new(file, syncobj);
    steps.push(Step::new(StepKind::SyncobjCreate, Got::Syncobj { syncobj }));
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, u64::from(syncobj), 0);
    exec(file, queue, signal, steps)?;
    let mut wait = DrmSyncobjWait {
        handles: ptr::from_ref(&syncobj) as u64,
        timeout_nsec: SYNCOBJ_WAIT_NO_DEADLINE,
        count_handles: 1,
        ..Default::default()
    };
    let waited = ioctl(file, DRM_IOCTL_SYNCOBJ_WAIT, &mut wait);
    check_ban_before_wait_result(file, queue, StepKind::SyncobjWait, waited, steps)?;
    stored(system, vram, steps)?;
    syncobj_handle.destroy(steps)
}

fn run_user_fence_exec(
    file: &File,
    queue: u32,
    system: &Object,
    vram: &Object,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    for object in [system, vram] {
        object.mapping.write(STORED, &[0; 4]);
    }
    steps.push(Step::new(StepKind::Clear, Got::Nothing));
    let fence = sync(DRM_XE_SYNC_TYPE_USER_FENCE, ADDRESS + FENCE, DONE);
    exec(file, queue, fence, steps)?;
    let mut wait = DrmXeWaitUserFence {
        addr: system.mapping.addr as u64 + FENCE,
        op: narrow(DRM_XE_UFENCE_WAIT_OP_EQ),
        value: DONE,
        mask: u64::MAX,
        timeout: WAIT_USER_FENCE_FOREVER,
        exec_queue_id: queue,
        ..Default::default()
    };
    let waited = ioctl(file, DRM_IOCTL_XE_WAIT_USER_FENCE, &mut wait);
    check_ban_before_wait_result(file, queue, StepKind::WaitUserFence, waited, steps)?;
    stored(system, vram, steps)
}

fn check_ban_before_wait_result(
    file: &File,
    queue: u32,
    wait: StepKind,
    waited: Result<(), MemtestError>,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let banned = ftlproxy_xe_host::queue::banned(queue, |cmd, ban| ioctl(file, cmd, ban))
        .map_err(failed(StepKind::QueueBan))?;
    if banned {
        return Err(failed(StepKind::QueueBan)(MemtestError::QueueBanned {
            queue,
        }));
    }
    steps.push(Step::new(StepKind::QueueBan, Got::Nothing));
    waited.map_err(failed(wait))?;
    steps.push(Step::new(wait, Got::Nothing));
    Ok(())
}

fn write_batch(mapping: &Mapping) -> usize {
    let batch: Vec<u8> = [
        store_data_imm(ADDRESS + STORED as u64, SYSTEM_VALUE),
        store_data_imm(SECOND_ADDRESS + STORED as u64, VRAM_VALUE),
    ]
    .into_iter()
    .flatten()
    .chain([MI_BATCH_BUFFER_END, MI_NOOP])
    .flat_map(u32::to_ne_bytes)
    .collect();
    mapping.write(0, &batch);
    batch.len()
}

fn queue_create<'file>(
    file: &'file File,
    vm: u32,
    steps: &mut Vec<Step>,
) -> Result<Handle<'file, DrmXeExecQueueDestroy>, Failed> {
    let engine = engine(file).map_err(failed(StepKind::QueueCreate))?;
    let mut create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: vm,
        instances: ptr::from_ref(&engine) as u64,
        ..Default::default()
    };
    ioctl(file, DRM_IOCTL_XE_EXEC_QUEUE_CREATE, &mut create)
        .map_err(failed(StepKind::QueueCreate))?;
    let queue = create.exec_queue_id;
    let got = Got::Queue {
        queue,
        engine_class: engine.engine_class,
    };
    steps.push(Step::new(StepKind::QueueCreate, got));
    Ok(Handle::new(file, queue))
}

fn engine(file: &File) -> Result<DrmXeEngineClassInstance, MemtestError> {
    let data = query(file, DRM_XE_DEVICE_QUERY_ENGINES)?;
    let engines: Vec<_> = query::engines(&data)
        .map_err(|_| MemtestError::EnginesMalformed)?
        .collect();
    [DRM_XE_ENGINE_CLASS_RENDER, DRM_XE_ENGINE_CLASS_COMPUTE]
        .into_iter()
        .find_map(|class| {
            let class = narrow(class);
            engines.iter().find(|engine| engine.engine_class == class)
        })
        .copied()
        .ok_or(MemtestError::NoRenderOrComputeEngine)
}

fn exec(file: &File, queue: u32, sync: DrmXeSync, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let mut exec = DrmXeExec {
        exec_queue_id: queue,
        num_syncs: 1,
        syncs: ptr::from_ref(&sync) as u64,
        address: BATCH_ADDRESS,
        num_batch_buffer: 1,
        ..Default::default()
    };
    ioctl(file, DRM_IOCTL_XE_EXEC, &mut exec).map_err(failed(StepKind::Exec))?;
    steps.push(Step::new(StepKind::Exec, Got::Nothing));
    Ok(())
}

fn sync(type_: u32, target: u64, value: u64) -> DrmXeSync {
    let mut sync = DrmXeSync {
        type_,
        flags: DRM_XE_SYNC_FLAG_SIGNAL,
        timeline_value: value,
        ..Default::default()
    };
    sync.anon_1.bindgen_union_field = [target];
    sync
}

fn stored(system: &Object, vram: &Object, steps: &mut Vec<Step>) -> Result<(), Failed> {
    let dword = |object: &Object| {
        let bytes = object.mapping.read(STORED, 4);
        u32::from_ne_bytes(bytes.try_into().expect("four bytes"))
    };
    let (system, vram) = (dword(system), dword(vram));
    if (system, vram) != (SYSTEM_VALUE, VRAM_VALUE) {
        let missing = MemtestError::StoredDwordsMissing { system, vram };
        return Err(failed(StepKind::ReadBack)(missing));
    }
    steps.push(Step::new(StepKind::ReadBack, Got::Stored { system, vram }));
    Ok(())
}
