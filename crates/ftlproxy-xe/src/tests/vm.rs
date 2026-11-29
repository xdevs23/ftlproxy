// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::NonZeroU32;

use ftlproxy_core::walk::{
    Backing, Binding, CallerSpan, Completion, MemoryObject, Name, Registry, SubmittedWork, Walk,
};
use ftlproxy_uapi_xe::*;
use ftlproxy_walk::Reported;
use ftlproxy_wire::Errno;
use zerocopy::{FromBytes, IntoBytes};

use super::{Recorder, Seen, refuses, walked};
use crate::vm::{Madvise, VmBind, VmCreate, VmGetProperty, VmQueryMemRangeAttrs};
use crate::{Refusal, Use, Xe};

fn bind(num_binds: u32) -> DrmXeVmBind {
    let mut bind = DrmXeVmBind {
        vm_id: 1,
        exec_queue_id: 3,
        num_binds,
        num_syncs: 2,
        ..Default::default()
    };
    let op = inline_op(&mut bind);
    op.obj = 7;
    op.addr = 0x10_0000;
    op.range = 0x2000;
    op.anon_1.bindgen_union_field = [0x1000];
    bind
}

fn inline_op(bind: &mut DrmXeVmBind) -> &mut DrmXeVmBindOp {
    zerocopy::transmute_mut!(&mut bind.anon_1)
}

#[test]
fn a_bind_names_its_vm_and_its_object_inline_or_points_to_its_operations() {
    let one = walked::<VmBind>(bind(1));
    assert_eq!(one.first(), Some(&Seen::MustBeZero));
    assert_eq!(
        one.get(1),
        Some(&Seen::Names(Name::Vm {
            unknown: Errno::EINVAL
        }))
    );
    let map = Binding::Map {
        addr: 0x10_0000,
        range: 0x2000,
        backing: Backing::Object { offset: 0x1000 },
        writable: true,
    };
    assert!(one.contains(&Seen::Binds(7, map)));
    assert!(one.contains(&Seen::Uses(Some(Use::VmBindOperation(0)))));
    let work = SubmittedWork::Bind {
        queue: Some(3),
        completion: None,
        empty: false,
    };
    assert!(one.contains(&Seen::Syncs(2, work)));
    let two = walked::<VmBind>(bind(2));
    assert!(two.contains(&Seen::Array(2)));
    assert!(!two.iter().any(|seen| matches!(seen, Seen::Binds(..))));
    let none = walked::<VmBind>(bind(0));
    assert!(!none.iter().any(|seen| matches!(seen, Seen::Binds(..))));
    let empty = SubmittedWork::Bind {
        queue: Some(3),
        completion: None,
        empty: true,
    };
    assert!(none.contains(&Seen::Syncs(2, empty)));
    let many = DrmXeVmBind {
        num_syncs: DRM_XE_MAX_SYNCS + 1,
        ..bind(1)
    };
    assert!(refuses::<VmBind>(many, Refusal::TooManySyncs));
}

#[test]
fn each_bind_operation_reports_what_it_maps() {
    let binding = |op, flags| {
        let mut bind = bind(1);
        let inline = inline_op(&mut bind);
        inline.op = op;
        inline.flags = flags;
        if flags & DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR != 0 {
            inline.obj = 0;
            inline.anon_1.bindgen_union_field = [0];
        }
        walked::<VmBind>(bind)
            .into_iter()
            .find_map(|seen| match seen {
                Seen::Binds(_, binding) => Some(binding),
                _ => None,
            })
    };
    let (addr, range) = (0x10_0000, 0x2000);
    let map = |backing| {
        Some(Binding::Map {
            addr,
            range,
            backing,
            writable: true,
        })
    };
    let null = DRM_XE_VM_BIND_FLAG_NULL;
    let mirror = DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR;
    assert_eq!(binding(DRM_XE_VM_BIND_OP_MAP, null), map(Backing::Null));
    let same = Backing::Memory { addr };
    assert_eq!(binding(DRM_XE_VM_BIND_OP_MAP, mirror), map(same));
    let unmap = Some(Binding::Unmap { addr, range });
    assert_eq!(binding(DRM_XE_VM_BIND_OP_UNMAP, 0), unmap);
    let all = binding(DRM_XE_VM_BIND_OP_UNMAP_ALL, 0);
    assert_eq!(all, Some(Binding::UnmapAll));
    let prefetch = binding(DRM_XE_VM_BIND_OP_PREFETCH, 0);
    assert_eq!(prefetch, Some(Binding::Keep));
    let read_only = binding(DRM_XE_VM_BIND_OP_MAP, DRM_XE_VM_BIND_FLAG_READONLY);
    assert!(matches!(
        read_only,
        Some(Binding::Map {
            writable: false,
            ..
        })
    ));
}

pub(super) fn userptr(obj: u32, flags: u32, addr: u64, range: u64) -> DrmXeVmBind {
    let mut bind = bind(1);
    let op = inline_op(&mut bind);
    (op.op, op.obj, op.flags, op.range) = (DRM_XE_VM_BIND_OP_MAP_USERPTR, obj, flags, range);
    op.anon_1.bindgen_union_field = [addr];
    bind
}

#[test]
fn a_userptr_maps_the_object_that_the_visitor_has_for_the_memory() {
    let walked = |mut bind: DrmXeVmBind, memory| {
        let mut recorder = Recorder {
            memory,
            ..Recorder::default()
        };
        VmBind::walk(&mut bind, &mut recorder).unwrap();
        (recorder.seen, bind)
    };
    let read_only = DRM_XE_VM_BIND_FLAG_READONLY;
    let map = |backing| Binding::Map {
        addr: 0x10_0000,
        range: 0x2000,
        backing,
        writable: false,
    };
    let object = NonZeroU32::new(9).unwrap();
    let in_object = MemoryObject {
        object,
        offset: 0x3000,
    };
    let (seen, mut bind) = walked(userptr(0, read_only, 0x7000, 0x2000), Some(in_object));
    let memory = CallerSpan {
        addr: 0x7000,
        len: 0x2000,
        writable: false,
    };
    let replaced = |value: &[u8]| Seen::Replaced(value.to_vec());
    let converted = [
        Seen::MemoryObject(memory),
        replaced(DRM_XE_VM_BIND_OP_MAP_USERPTR.as_bytes()),
        replaced(0u32.as_bytes()),
        replaced(0x7000u64.as_bytes()),
        Seen::BindsMemory(object, map(Backing::Object { offset: 0x3000 })),
    ];
    let in_order = seen.windows(converted.len()).any(|seen| seen == converted);
    assert!(in_order, "the fields of the caller go to the visitor first");
    let op = inline_op(&mut bind);
    let fields = (op.op, op.obj, op.anon_1.bindgen_union_field);
    assert_eq!(fields, (DRM_XE_VM_BIND_OP_MAP, 9, [0x3000]));

    let (seen, _) = walked(userptr(0, read_only, 0x7000, 0x2000), None);
    let memory = map(Backing::Memory { addr: 0x7000 });
    assert!(seen.contains(&Seen::Binds(0, memory)));
}

#[test]
fn a_cpu_mirror_maps_the_object_of_the_same_caller_addresses() {
    let mut bind = bind(1);
    let operation = inline_op(&mut bind);
    operation.flags = DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR
        | DRM_XE_VM_BIND_FLAG_MADVISE_AUTORESET
        | DRM_XE_VM_BIND_FLAG_READONLY;
    operation.addr = 0x7000;
    operation.range = 0x2000;
    operation.obj = 0;
    operation.anon_1.bindgen_union_field = [0];
    let object = NonZeroU32::new(9).unwrap();
    let mut recorder = Recorder {
        memory: Some(MemoryObject {
            object,
            offset: 0x3000,
        }),
        ..Recorder::default()
    };
    VmBind::walk(&mut bind, &mut recorder).unwrap();
    let operation = inline_op(&mut bind);
    assert_eq!(operation.op, DRM_XE_VM_BIND_OP_MAP);
    assert_eq!(operation.obj, 9);
    assert_eq!(operation.anon_1.bindgen_union_field, [0x3000]);
    assert_eq!(operation.flags, DRM_XE_VM_BIND_FLAG_READONLY);
    let memory = CallerSpan {
        addr: 0x7000,
        len: 0x2000,
        writable: false,
    };
    assert!(recorder.seen.contains(&Seen::MemoryObject(memory)));
    let binding = Binding::Map {
        addr: 0x7000,
        range: 0x2000,
        backing: Backing::Object { offset: 0x3000 },
        writable: false,
    };
    assert!(recorder.seen.contains(&Seen::BindsMemory(object, binding)));
}

#[test]
fn a_userptr_takes_no_object_as_xe_does() {
    let map_only = [
        DRM_XE_VM_BIND_FLAG_NULL,
        DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR,
        DRM_XE_VM_BIND_FLAG_DECOMPRESS,
    ];
    for flag in map_only {
        let flagged = userptr(0, flag, 0x7000, 0x2000);
        assert!(refuses::<VmBind>(flagged, Refusal::UserMemoryFlag));
    }
    let with_object = userptr(7, 0, 0x7000, 0x2000);
    assert!(refuses::<VmBind>(with_object, Refusal::UserMemoryObject));
}

#[test]
fn a_userptr_takes_any_pat_index_as_the_guest_has_no_pat_table() {
    for pat_index in [0, 3, 19] {
        let mut taken = userptr(0, 0, 0x7000, 0x2000);
        inline_op(&mut taken).pat_index = pat_index;
        let denied = |seen: &Seen| matches!(seen, Seen::Denied(_));
        assert!(!walked::<VmBind>(taken).iter().any(denied));
    }
}

#[test]
fn every_flag_is_a_use_and_unknown_flags_are_refused() {
    let create = |flags| DrmXeVmCreate {
        flags,
        ..Default::default()
    };
    let lr = DRM_XE_VM_CREATE_FLAG_LR_MODE;
    let scratch = DRM_XE_VM_CREATE_FLAG_SCRATCH_PAGE;
    let seen = walked::<VmCreate>(create(lr | scratch));
    assert!(seen.contains(&Seen::Uses(Some(Use::VmCreateFlag(lr)))));
    assert!(seen.contains(&Seen::Uses(Some(Use::VmCreateFlag(scratch)))));
    assert!(seen.contains(&Seen::Names(Name::NewVm {
        completion: Completion::UserFence
    })));
    assert!(refuses::<VmCreate>(create(1 << 4), Refusal::UnknownFlag));
}

#[test]
fn asking_for_the_number_of_ranges_drops_the_element_size_too() {
    let query = DrmXeVmQueryMemRangeAttr {
        num_mem_ranges: 3,
        sizeof_mem_range_attr: size_of::<DrmXeMemRangeAttr>() as u64,
        ..Default::default()
    };
    let ioctl = Xe
        .ioctl::<Reported>(ftlproxy_uapi::ioc_nr(DRM_IOCTL_XE_VM_QUERY_MEM_RANGE_ATTRS))
        .unwrap();
    let mut args = query.as_bytes().to_vec();
    ioctl.walk(&mut args, &mut Reported::ask()).unwrap();
    let asking = DrmXeVmQueryMemRangeAttr::read_from_bytes(&args).unwrap();
    assert_eq!(
        (asking.num_mem_ranges, asking.sizeof_mem_range_attr),
        (0, 0)
    );

    let wrong_size = DrmXeVmQueryMemRangeAttr {
        sizeof_mem_range_attr: 1,
        ..query
    };
    assert!(refuses::<VmQueryMemRangeAttrs>(
        wrong_size,
        Refusal::ElementSize
    ));
}

#[test]
fn the_vm_of_a_call_on_its_attributes_is_a_name_with_the_error_of_xe() {
    let attributes = |unknown| Seen::Names(Name::VmAttributes { unknown });
    let property = DrmXeVmGetProperty {
        vm_id: 2,
        property: DRM_XE_VM_GET_PROPERTY_FAULTS,
        ..Default::default()
    };
    assert!(walked::<VmGetProperty>(property).contains(&attributes(Errno::ENOENT)));
    let query = DrmXeVmQueryMemRangeAttr {
        vm_id: 2,
        ..Default::default()
    };
    assert!(walked::<VmQueryMemRangeAttrs>(query).contains(&attributes(Errno::EINVAL)));
    let advice = DrmXeMadvise {
        vm_id: 2,
        type_: DRM_XE_MEM_RANGE_ATTR_PAT,
        ..Default::default()
    };
    assert!(walked::<Madvise>(advice).contains(&attributes(Errno::EINVAL)));
}

#[test]
fn madvise_takes_no_file_descriptor() {
    let mut advice = DrmXeMadvise {
        type_: DRM_XE_MEM_RANGE_ATTR_PREFERRED_LOC,
        ..Default::default()
    };
    advice.anon_1.bindgen_union_field = [3, 0];
    assert!(refuses::<Madvise>(advice, Refusal::FileDescriptor));
    advice.anon_1.bindgen_union_field = [u64::from(u32::MAX), 0];
    assert!(walked::<Madvise>(advice).contains(&Seen::Uses(Some(Use::MadviseAttribute(0)))));
}
