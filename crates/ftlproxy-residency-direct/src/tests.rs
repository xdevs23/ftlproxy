// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU32;

use ftlproxy_backend_objects::Usage;
use ftlproxy_host_driver::bind::RewrittenBind;
use ftlproxy_wire::pages::PageRun;
use ftlproxy_wire::session::VmId;
use vm_memory::GuestAddress;

use super::*;

const PAGE: u64 = 4096;
const OBJECT: ObjectId = ObjectId(NonZeroU32::MIN);
const VM: SessionVm = SessionVm::Created(VmId(NonZeroU32::MIN));
const UNMAPPED: Span<u64> = 0x1000..0x2000;
const MAPPED_AT: u64 = 0x4000;

struct Finishing(usize);

impl GuestBindRewrite for Finishing {
    fn rewrite_guest_bind(
        &self,
        args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        objects.unmap(UNMAPPED);
        let _maps = objects.map_pages(OBJECT, 0, PAGE, MAPPED_AT, false)?;
        for _ in 0..self.0 {
            objects.finish_operation()?;
        }
        Ok(RewrittenBind {
            args: args.to_vec(),
            segments: segments.to_vec(),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Changed {
    Map(Span<u64>),
    Unmap(Span<u64>),
}

fn rewrite(finishes: usize) -> Result<Vec<Changed>, Errno> {
    let memory = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x10000)]).unwrap();
    let direct = Direct::new(Finishing(finishes));
    let runs = vec![PageRun { addr: 0, len: PAGE }];
    let resident = direct.resident(New::GuestRam { size: PAGE, runs }, &memory)?;
    let mut residents = HashMap::from([(OBJECT, resident)]);
    let recorded = [(None, Binding::Keep), (None, Binding::Keep)];
    let context = BindContext {
        recorded: &recorded,
        memory: &memory,
        usage: &Usage::new(None),
        residents: &mut residents,
    };
    let rewritten = direct.rewrite(b"args", b"segments", VM, context)?;
    assert_eq!(
        (&rewritten.args[..], &rewritten.segments[..]),
        (&b"args"[..], &b"segments"[..])
    );
    Ok(rewritten
        .changes
        .into_iter()
        .map(|change| match change {
            MemoryChange::Map(run) => Changed::Map(run.addr..run.addr + run.len as u64),
            MemoryChange::Unmap(span) => Changed::Unmap(span),
        })
        .collect())
}

#[test]
fn a_rewrite_that_finishes_every_recorded_operation_keeps_its_changes_in_order() {
    assert_eq!(
        rewrite(2),
        Ok(vec![
            Changed::Unmap(UNMAPPED),
            Changed::Map(MAPPED_AT..MAPPED_AT + PAGE),
        ])
    );
}

#[test]
fn a_rewrite_that_finishes_fewer_operations_than_were_recorded_fails_the_bind() {
    assert_eq!(rewrite(1), Err(Errno::EIO));
}

#[test]
fn a_rewrite_that_finishes_more_operations_than_were_recorded_fails_the_bind() {
    assert_eq!(rewrite(3), Err(Errno::EIO));
}
