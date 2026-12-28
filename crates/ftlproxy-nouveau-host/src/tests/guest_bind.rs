// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Range as Span;

use ftlproxy_host_driver::bind::{GuestBindRewrite, GuestRamObjects, MemoryMap, RewrittenBind};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ, DRM_NOUVEAU_VM_BIND_OP_MAP, DRM_NOUVEAU_VM_BIND_OP_UNMAP,
    DRM_NOUVEAU_VM_BIND_RUN_ASYNC, DRM_NOUVEAU_VM_BIND_SPARSE, DrmNouveauSync, DrmNouveauVmBind,
    DrmNouveauVmBindOp,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment;
use ftlproxy_wire::session::ObjectId;
use zerocopy::IntoBytes;

use crate::NouveauHost;

#[derive(Default)]
struct Objects {
    guest_ram: Vec<ObjectId>,
    unmapped: Vec<Span<u64>>,
    finished: usize,
}

impl GuestRamObjects for Objects {
    fn is_in_guest_ram(&mut self, object: ObjectId) -> bool {
        self.guest_ram.contains(&object)
    }

    fn map_pages(
        &mut self,
        _: ObjectId,
        _: u64,
        _: u64,
        _: u64,
        _: bool,
        _: bool,
    ) -> Result<Vec<MemoryMap>, Errno> {
        unreachable!("nouveau maps no pages of guest RAM")
    }

    fn mapped_spans(&mut self, _: ObjectId) -> Vec<Span<u64>> {
        unreachable!("nouveau has no operation on every mapping of an object")
    }

    fn unmap(&mut self, span: Span<u64>) {
        self.unmapped.push(span);
    }

    fn finish_operation(&mut self) -> Result<(), Errno> {
        self.finished += 1;
        Ok(())
    }
}

fn op(op: u32, flags: u32, handle: u32, addr: u64) -> DrmNouveauVmBindOp {
    DrmNouveauVmBindOp {
        op,
        flags,
        handle,
        addr,
        range: 0x1000,
        ..Default::default()
    }
}

/// The arguments and the segments of an asynchronous bind of `ops`, which waits for one sync and
/// signals one, as the guest sends them.
fn bind(ops: &[DrmNouveauVmBindOp]) -> (Vec<u8>, Vec<u8>) {
    let args = DrmNouveauVmBind {
        op_count: u32::try_from(ops.len()).unwrap(),
        flags: DRM_NOUVEAU_VM_BIND_RUN_ASYNC,
        wait_count: 1,
        sig_count: 1,
        ..Default::default()
    };
    let sync = DrmNouveauSync {
        flags: DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ,
        handle: 4,
        timeline_value: 9,
    };
    let mut segments = Vec::new();
    if !ops.is_empty() {
        segment::append(&mut segments, ops.as_bytes()).unwrap();
    }
    segment::append(&mut segments, sync.as_bytes()).unwrap();
    segment::append(&mut segments, sync.as_bytes()).unwrap();
    (args.as_bytes().to_vec(), segments)
}

fn rewrite(
    (args, segments): &(Vec<u8>, Vec<u8>),
    objects: &mut Objects,
) -> Result<RewrittenBind, Errno> {
    NouveauHost.rewrite_guest_bind(args, segments, objects)
}

#[test]
fn a_bind_passes_through_and_leaves_the_ranges_whose_mappings_it_replaces() {
    let ops = [
        op(DRM_NOUVEAU_VM_BIND_OP_MAP, 0, 7, 0x10_0000),
        op(
            DRM_NOUVEAU_VM_BIND_OP_MAP,
            DRM_NOUVEAU_VM_BIND_SPARSE,
            0,
            0x20_0000,
        ),
        op(DRM_NOUVEAU_VM_BIND_OP_UNMAP, 0, 0, 0x30_0000),
        op(
            DRM_NOUVEAU_VM_BIND_OP_UNMAP,
            DRM_NOUVEAU_VM_BIND_SPARSE,
            0,
            0x40_0000,
        ),
    ];
    let sent = bind(&ops);
    let mut objects = Objects::default();
    let Ok(RewrittenBind::Ioctl { args, segments }) = rewrite(&sent, &mut objects) else {
        panic!("the bind passes through as an ioctl");
    };
    assert_eq!((args, segments), sent);
    assert_eq!(
        objects.unmapped,
        [
            0x10_0000..0x10_1000,
            0x30_0000..0x30_1000,
            0x40_0000..0x40_1000
        ]
    );
    assert_eq!(objects.finished, ops.len());
}

#[test]
fn a_bind_without_operations_passes_its_syncs_through() {
    let sent = bind(&[]);
    let mut objects = Objects::default();
    let Ok(RewrittenBind::Ioctl { args, segments }) = rewrite(&sent, &mut objects) else {
        panic!("the bind passes through as an ioctl");
    };
    assert_eq!((args, segments), sent);
    assert_eq!(objects.finished, 0);
}

#[test]
fn a_map_of_an_object_in_guest_ram_fails_as_nouveau_maps_no_memory_of_a_process() {
    let mut objects = Objects {
        guest_ram: Vec::from([ObjectId::new(7).unwrap()]),
        ..Objects::default()
    };
    let sent = bind(&[op(DRM_NOUVEAU_VM_BIND_OP_MAP, 0, 7, 0x10_0000)]);
    assert_eq!(rewrite(&sent, &mut objects).err(), Some(Errno::EOPNOTSUPP));
    let unmap = bind(&[op(DRM_NOUVEAU_VM_BIND_OP_UNMAP, 0, 0, 0x10_0000)]);
    assert!(rewrite(&unmap, &mut objects).is_ok());
}

#[test]
fn a_malformed_bind_fails_with_einval() {
    let mut objects = Objects::default();
    let unknown = bind(&[op(2, 0, 0, 0x10_0000)]);
    assert_eq!(rewrite(&unknown, &mut objects).err(), Some(Errno::EINVAL));
    let wrapping = bind(&[op(DRM_NOUVEAU_VM_BIND_OP_UNMAP, 0, 0, u64::MAX)]);
    assert_eq!(rewrite(&wrapping, &mut objects).err(), Some(Errno::EINVAL));
    let (mut args, segments) = bind(&[op(DRM_NOUVEAU_VM_BIND_OP_UNMAP, 0, 0, 0)]);
    args[0] = 2;
    let miscounted = (args, segments);
    assert_eq!(
        rewrite(&miscounted, &mut objects).err(),
        Some(Errno::EINVAL)
    );
    let short = (Vec::from([0; 4]), Vec::new());
    assert_eq!(rewrite(&short, &mut objects).err(), Some(Errno::EINVAL));
}
