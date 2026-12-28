// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU32;

use ftlproxy_core::walk::Completion;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{QueueId, SessionVm, VmId};

use super::Vms;

#[test]
fn a_vm_added_twice_keeps_its_default_bind_queue() {
    let vm = VmId::new(1).unwrap();
    let queue = QueueId(NonZeroU32::new(7).unwrap());
    let mut vms = Vms::new(None);
    vms.add(vm, Completion::Syncobj).unwrap();
    let created = vms.default_bind_queue(SessionVm::Created(vm), |_| Ok(queue));
    assert_eq!(created, Ok(queue));

    assert_eq!(vms.add(vm, Completion::Syncobj), Err(Errno::EIO));
    assert_eq!(vms.bind_queue(SessionVm::Created(vm)), Some(queue));
}
