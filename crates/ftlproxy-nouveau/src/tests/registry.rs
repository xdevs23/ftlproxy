// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::convert::Infallible;

use ftlproxy_core::DrmName;
use ftlproxy_core::driver::Driver;
use ftlproxy_core::walk::{ArgumentSize, Completion, Operation, Registry};
use ftlproxy_uapi::drm::{DRM_COMMAND_BASE, DRM_IOCTL_GEM_CLOSE};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nouveau::{
    DRM_IOCTL_NOUVEAU_GEM_PUSHBUF, DRM_IOCTL_NOUVEAU_SVM_BIND, DRM_IOCTL_NOUVEAU_SVM_INIT,
    DRM_NOUVEAU_GROBJ_ALLOC, DRM_NOUVEAU_NOTIFIEROBJ_ALLOC, DRM_NOUVEAU_NVIF,
};
use ftlproxy_wire::Errno;

use crate::{DRIVER_NAME, Nouveau, nr};

const FORWARDED: [u32; 12] = [
    nr::GETPARAM,
    nr::CHANNEL_ALLOC,
    nr::CHANNEL_FREE,
    nr::NVIF,
    nr::VM_INIT,
    nr::VM_BIND,
    nr::EXEC,
    nr::GET_ZCULL_INFO,
    nr::GEM_NEW,
    nr::GEM_CPU_PREP,
    nr::GEM_CPU_FINI,
    nr::GEM_INFO,
];

#[test]
fn the_vendor_is_the_nouveau_driver_whose_files_have_one_vm_that_signals_syncobjs() {
    assert_eq!(Nouveau::DRM_NAME, DRIVER_NAME);
    assert_eq!(DRIVER_NAME, "nouveau");
    assert_eq!(Nouveau.file_vm(), Some(Completion::Syncobj));
    ftlproxy_uapi::assert_indexed_table(Nouveau.commands());
}

#[test]
fn the_guest_forwards_the_ioctls_that_nvk_uses_and_no_other() {
    for forwarded in FORWARDED {
        assert!(Nouveau.forwards(forwarded), "{forwarded:#x}");
    }
    let legacy = [
        ioc_nr(DRM_IOCTL_NOUVEAU_GEM_PUSHBUF),
        ioc_nr(DRM_IOCTL_NOUVEAU_SVM_INIT),
        ioc_nr(DRM_IOCTL_NOUVEAU_SVM_BIND),
        DRM_COMMAND_BASE + DRM_NOUVEAU_GROBJ_ALLOC,
        DRM_COMMAND_BASE + DRM_NOUVEAU_NOTIFIEROBJ_ALLOC,
    ];
    for refused in legacy {
        assert!(!Nouveau.forwards(refused), "{refused:#x}");
        assert!(
            Nouveau.ioctl::<Infallible>(refused).is_none(),
            "{refused:#x}"
        );
    }
    let gem_close = ioc_nr(DRM_IOCTL_GEM_CLOSE);
    assert!(!Nouveau.forwards(gem_close));
    assert!(Nouveau.ioctl::<Infallible>(gem_close).is_some());
}

#[test]
fn the_guest_runs_no_nouveau_ioctl_itself_and_rewrites_no_reply() {
    for forwarded in FORWARDED {
        let operation = Operation {
            nr: forwarded,
            selector: None,
        };
        assert!(Nouveau.rewrite(operation).is_none());
    }
    let mut create = |_: u32, _: &mut [u8]| -> Result<(), Errno> {
        unreachable!("nouveau creates no object for memory of the caller")
    };
    let mut state = ftlproxy_core::driver::DriverState::default();
    assert_eq!(
        Nouveau.create_memory_object(4096, &mut state, &mut create),
        Err(Errno::EOPNOTSUPP)
    );
}

#[test]
fn nvif_is_in_the_table_of_the_guest_and_takes_as_many_bytes_as_its_caller_sets() {
    let index = usize::try_from(DRM_NOUVEAU_NVIF).unwrap();
    let nvif = Nouveau.commands()[index].expect("NVIF in the table");
    assert_eq!(ioc_nr(nvif.cmd), nr::NVIF);
    assert_eq!(
        Nouveau.argument_size(nr::NVIF),
        Some(ArgumentSize::CallerSized)
    );
    for fixed in FORWARDED
        .into_iter()
        .filter(|forwarded| *forwarded != nr::NVIF)
    {
        assert_eq!(Nouveau.argument_size(fixed), Some(ArgumentSize::Struct));
    }
}
