// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_host_driver::bind::{BindError, MemoryBindError};
use ftlproxy_host_driver::unknown_device::UnknownDevice;
use ftlproxy_wire::session::{SessionVm, VmId};

use super::*;

#[test]
fn an_error_number_is_the_error_of_the_system_with_that_number() {
    assert_eq!(io_error(Errno::EINVAL).raw_os_error(), Some(libc::EINVAL));
}

#[test]
fn only_whole_pages_of_16_kib_are_whole_on_a_host_with_such_pages() {
    let page = NonZeroU64::new(16 * 1024).unwrap();
    assert_eq!(whole_pages(0x4000, 0x8000, page), Some(0x4000..0xc000));
    assert_eq!(whole_pages(0x1000, 0x4000, page), None);
    assert_eq!(whole_pages(0x4000, 0x1000, page), None);
}

#[test]
fn a_denied_call_keeps_the_denial_as_its_source() {
    let error = CallError::from(Denied::MustBeZero);

    let source = error.source().expect("a denial is the cause of the error");

    assert!(matches!(
        source.downcast_ref::<Denied>(),
        Some(Denied::MustBeZero)
    ));
}

#[test]
fn a_bind_of_a_device_that_the_vendor_does_not_know_keeps_why_as_its_source() {
    let error = MemoryError::Bind(MemoryBindError::UnknownDevice(
        UnknownDevice::GenerationUnreported,
    ));

    let source = error
        .source()
        .expect("the reason is the cause of the error");

    assert!(matches!(
        source.downcast_ref::<UnknownDevice>(),
        Some(UnknownDevice::GenerationUnreported)
    ));
}

#[test]
fn an_unknown_vm_error_names_the_missing_vm_as_a_complete_phrase() {
    let created = MemoryError::UnknownVm(SessionVm::Created(VmId::new(9).unwrap()));
    assert_eq!(created.to_string(), "the session has no vm 9");
    let file = MemoryError::UnknownVm(SessionVm::OfFile);
    assert_eq!(file.to_string(), "the session has no file vm");
}

#[test]
fn memory_error_maps_refusals_to_errnos_and_unfinished_or_lost_to_none() {
    assert_eq!(MemoryError::Lost.refused_errno(), None);
    assert_eq!(
        MemoryError::Bind(MemoryBindError::Bind(BindError::Unfinished(Errno::EIO))).refused_errno(),
        None
    );
    assert_eq!(
        MemoryError::Unbind(BindError::Unfinished(Errno::EIO)).refused_errno(),
        None
    );
    assert_eq!(
        MemoryError::UnknownVm(SessionVm::OfFile).refused_errno(),
        Some(Errno::ENOENT)
    );
    assert_eq!(
        MemoryError::UnbindRange.refused_errno(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        MemoryError::Run {
            run: 0,
            fault: RunFault::NotPages,
        }
        .refused_errno(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        MemoryError::Bind(MemoryBindError::Unreachable).refused_errno(),
        Some(Errno::EFAULT)
    );
    assert_eq!(
        MemoryError::Bind(MemoryBindError::NoCoherentMapping).refused_errno(),
        Some(Errno::EOPNOTSUPP)
    );
    assert_eq!(
        MemoryError::Bind(MemoryBindError::UnknownDevice(
            UnknownDevice::GenerationUnreported
        ))
        .refused_errno(),
        Some(Errno::ENODEV)
    );
    assert_eq!(
        MemoryError::Bind(MemoryBindError::DeviceQuery(Errno::EBUSY)).refused_errno(),
        Some(Errno::EBUSY)
    );
    assert_eq!(
        MemoryError::Bind(MemoryBindError::Bind(BindError::Refused(Errno::ENOMEM))).refused_errno(),
        Some(Errno::ENOMEM)
    );
    assert_eq!(
        MemoryError::Unbind(BindError::Refused(Errno::EINVAL)).refused_errno(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        MemoryError::Bind(MemoryBindError::Bind(BindError::TooManyOperations)).refused_errno(),
        Some(Errno::ENOMEM)
    );
    assert_eq!(
        MemoryError::Unbind(BindError::TooManyOperations).refused_errno(),
        Some(Errno::ENOMEM)
    );
}
